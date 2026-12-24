use crate::app::constants::{
    COMPRESS_FRAME_BYTES, COMPRESS_MIN_BYTES, COMPRESS_STEP_BYTES, DEFLATE_STORED_LAST, GZIP,
    GZIP_HEADER, GZIP_LEVEL, GZIP_STORED_LEVEL, MAX_IDLE_ENCODERS, MAX_REQUEST_BYTES, VARY_VALUE,
    WEIGHT_PREFIX, ZSTD, ZSTD_BLOCK_HEADER_BYTES, ZSTD_BLOCK_SIZE_SHIFT, ZSTD_LEVEL, ZSTD_RAW_LAST,
    ZSTD_STORED_LEVEL,
};
use crc32fast::Hasher;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::DeflateEncoder;
use hyper::Response;
use hyper::body::{Body, Bytes, Frame, SizeHint};
use hyper::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, HeaderMap, HeaderValue, VARY,
};
use std::cell::RefCell;
use std::error::Error;
use std::future::Future;
use std::io::{Read, Result, Write};
use std::mem::{replace, take};
use std::pin::{Pin, pin};
use std::task::{Context, Poll};
use tokio::task::yield_now;
use zstd::stream::raw::{Encoder as ZstdEncoder, Operation};
use zstd::stream::read::Decoder as ZstdDecoder;
use zstd::stream::zio::Writer;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Coding {
    Gzip,
    Zstd,
}

#[derive(Clone)]
pub struct Open {
    pub bytes: Bytes,
    pub coding: Option<Coding>,
    sum: u32,
    size: u32,
}

#[derive(Default)]
pub struct Encoders {
    gzip: RefCell<Vec<DeflateEncoder<Vec<u8>>>>,
    zstd: RefCell<Vec<ZstdEncoder<'static>>>,
}

pub struct Compressed<B> {
    body: B,
    state: State,
    rest: Bytes,
    spent: usize,
    encoders: &'static Encoders,
}

enum State {
    Plain,
    Gzip(DeflateEncoder<Vec<u8>>, Hasher, u32),
    Zstd(Writer<Vec<u8>, ZstdEncoder<'static>>),
    Done,
}

pub fn compress<B: Body>(
    mut reply: Response<B>,
    coding: Option<Coding>,
    encoders: &'static Encoders,
) -> Response<Compressed<B>> {
    let size = reply.body().size_hint();
    let skipped = reply.headers().contains_key(CONTENT_ENCODING)
        || size.upper().is_some_and(|size| size < COMPRESS_MIN_BYTES);
    let state = match coding
        .filter(|_| !skipped)
        .map(|coding| (coding, State::start(coding, size.exact(), encoders)))
    {
        Some((coding, Ok(state))) => {
            let headers = reply.headers_mut();
            headers.remove(CONTENT_LENGTH);
            headers.insert(CONTENT_ENCODING, coding.value());
            headers.append(VARY, HeaderValue::from_static(VARY_VALUE));
            state
        }
        _ => State::Plain,
    };
    reply.map(|body| Compressed {
        body,
        state,
        rest: Bytes::new(),
        spent: 0,
        encoders,
    })
}

impl Coding {
    pub fn name(self) -> &'static str {
        match self {
            Coding::Gzip => GZIP,
            Coding::Zstd => ZSTD,
        }
    }

    pub fn value(self) -> HeaderValue {
        HeaderValue::from_static(self.name())
    }

    pub fn named(name: &str) -> Option<Self> {
        [Coding::Gzip, Coding::Zstd]
            .into_iter()
            .find(|coding| name.trim().eq_ignore_ascii_case(coding.name()))
    }

    pub fn accepted(headers: &HeaderMap) -> Option<Self> {
        let offers = headers
            .get_all(ACCEPT_ENCODING)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','));
        offers
            .filter_map(|offer| {
                let (name, weight) = offer.split_once(';').unwrap_or((offer, ""));
                let refused = weight
                    .trim()
                    .strip_prefix(WEIGHT_PREFIX)
                    .is_some_and(|weight| weight.parse() == Ok(0.0));
                Self::named(name).filter(|_| !refused)
            })
            .max()
    }

    pub fn expand(self, body: &[u8]) -> Result<Vec<u8>> {
        let mut plain = Vec::new();
        let limit = MAX_REQUEST_BYTES as u64 + 1;
        match self {
            Coding::Gzip => GzDecoder::new(body).take(limit).read_to_end(&mut plain)?,
            Coding::Zstd => ZstdDecoder::new(body)?
                .take(limit)
                .read_to_end(&mut plain)?,
        };
        Ok(plain)
    }
}

impl Open {
    pub fn new(coding: Option<Coding>, plain: Vec<u8>) -> Result<Self> {
        let size = plain.len() as u32;
        let (bytes, sum) = match coding {
            None => (plain, 0),
            Some(Coding::Gzip) => {
                let mut encoder =
                    DeflateEncoder::new(GZIP_HEADER.to_vec(), Compression::new(GZIP_STORED_LEVEL));
                encoder.write_all(&plain)?;
                encoder.flush()?;
                (take(encoder.get_mut()), crc32fast::hash(&plain))
            }
            Some(Coding::Zstd) => {
                let mut writer = Writer::new(Vec::new(), ZstdEncoder::new(ZSTD_STORED_LEVEL)?);
                writer.write_all(&plain)?;
                writer.flush()?;
                (take(writer.writer_mut()), 0)
            }
        };
        Ok(Self {
            bytes: bytes.into(),
            coding,
            sum,
            size,
        })
    }

    pub fn close(&self, tail: Vec<u8>) -> Option<Bytes> {
        let Some(coding) = self.coding else {
            return Some(tail.into());
        };
        let length = u16::try_from(tail.len()).ok()?;
        Some(Bytes::from(match coding {
            Coding::Gzip => {
                let mut sum = Hasher::new_with_initial(self.sum);
                sum.update(&tail);
                let size = self.size.wrapping_add(length.into());
                [
                    &[DEFLATE_STORED_LAST][..],
                    &length.to_le_bytes(),
                    &(!length).to_le_bytes(),
                    &tail,
                    &sum.finalize().to_le_bytes(),
                    &size.to_le_bytes(),
                ]
                .concat()
            }
            Coding::Zstd => {
                let header =
                    ((u32::from(length) << ZSTD_BLOCK_SIZE_SHIFT) | ZSTD_RAW_LAST).to_le_bytes();
                [&header[..ZSTD_BLOCK_HEADER_BYTES], &tail].concat()
            }
        }))
    }
}

impl State {
    fn start(coding: Coding, size: Option<u64>, idle: &Encoders) -> Result<Self> {
        Ok(match coding {
            Coding::Gzip => {
                let mut encoder = idle.gzip.borrow_mut().pop().unwrap_or_else(|| {
                    DeflateEncoder::new(Vec::new(), Compression::new(GZIP_LEVEL))
                });
                encoder.get_mut().extend_from_slice(&GZIP_HEADER);
                State::Gzip(encoder, Hasher::new(), 0)
            }
            Coding::Zstd => {
                let mut encoder = match idle.zstd.borrow_mut().pop() {
                    Some(encoder) => encoder,
                    None => ZstdEncoder::new(ZSTD_LEVEL)?,
                };
                encoder.set_pledged_src_size(size)?;
                State::Zstd(Writer::new(Vec::new(), encoder))
            }
        })
    }

    fn write(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        let packed = match self {
            State::Gzip(encoder, sum, size) => {
                encoder.write_all(data)?;
                sum.update(data);
                *size = size.wrapping_add(data.len() as u32);
                encoder.get_mut()
            }
            State::Zstd(writer) => {
                writer.write_all(data)?;
                writer.writer_mut()
            }
            State::Plain | State::Done => return Ok(Vec::new()),
        };
        Ok(if packed.len() < COMPRESS_FRAME_BYTES {
            Vec::new()
        } else {
            take(packed)
        })
    }

    fn finish(self, idle: &Encoders) -> Result<Vec<u8>> {
        Ok(match self {
            State::Gzip(mut encoder, sum, size) => {
                let mut bytes = encoder.reset(Vec::new())?;
                bytes.extend_from_slice(&sum.finalize().to_le_bytes());
                bytes.extend_from_slice(&size.to_le_bytes());
                keep(&idle.gzip, encoder);
                bytes
            }
            State::Zstd(mut writer) => {
                writer.finish()?;
                let (bytes, mut encoder) = writer.into_inner();
                encoder.reinit()?;
                keep(&idle.zstd, encoder);
                bytes
            }
            State::Plain | State::Done => Vec::new(),
        })
    }
}

fn keep<T>(idle: &RefCell<Vec<T>>, encoder: T) {
    let mut idle = idle.borrow_mut();
    if idle.len() < MAX_IDLE_ENCODERS {
        idle.push(encoder);
    }
}

impl<B> Body for Compressed<B>
where
    B: Body<Data = Bytes> + Unpin,
    B::Error: Into<Box<dyn Error + Send + Sync>>,
{
    type Data = Bytes;
    type Error = Box<dyn Error + Send + Sync>;

    fn poll_frame(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        loop {
            match this.state {
                State::Plain => {
                    return Pin::new(&mut this.body)
                        .poll_frame(context)
                        .map_err(Into::into);
                }
                State::Done => return Poll::Ready(None),
                State::Gzip(..) | State::Zstd(_) => {}
            }
            if this.spent >= COMPRESS_STEP_BYTES && this.rest.len() >= COMPRESS_STEP_BYTES {
                this.spent = 0;
                if pin!(yield_now()).poll(context).is_pending() {
                    return Poll::Pending;
                }
            }
            let packed = if this.rest.is_empty() {
                let Poll::Ready(frame) = Pin::new(&mut this.body).poll_frame(context) else {
                    this.spent = 0;
                    return Poll::Pending;
                };
                match frame {
                    Some(Ok(frame)) => {
                        this.rest = frame.into_data().unwrap_or_default();
                        continue;
                    }
                    Some(Err(error)) => return Poll::Ready(Some(Err(error.into()))),
                    None => replace(&mut this.state, State::Done).finish(this.encoders),
                }
            } else {
                let data = this.rest.split_to(this.rest.len().min(COMPRESS_STEP_BYTES));
                this.spent += data.len();
                this.state.write(&data)
            };
            match packed {
                Ok(bytes) if bytes.is_empty() => {}
                Ok(bytes) => return Poll::Ready(Some(Ok(Frame::data(bytes.into())))),
                Err(error) => return Poll::Ready(Some(Err(error.into()))),
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        match self.state {
            State::Plain => self.body.is_end_stream(),
            State::Done => true,
            State::Gzip(..) | State::Zstd(_) => false,
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self.state {
            State::Plain => self.body.size_hint(),
            _ => SizeHint::default(),
        }
    }
}
