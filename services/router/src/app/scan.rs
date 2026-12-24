use crate::app::constants::METHOD_KEY;
use memchr::memchr2;

pub enum Envelope<'a> {
    Call(&'a [u8]),
    Batch,
    Other,
}

#[inline]
pub fn envelope(body: &[u8]) -> Envelope<'_> {
    match body.get(skip_space(body, 0)) {
        Some(b'{') => match member(body, METHOD_KEY).and_then(string) {
            Some(method) => Envelope::Call(method),
            None => Envelope::Other,
        },
        Some(b'[') => Envelope::Batch,
        _ => Envelope::Other,
    }
}

pub fn member<'a>(object: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let mut at = skip_space(object, 0);
    if *object.get(at)? != b'{' {
        return None;
    }
    at = skip_space(object, at + 1);
    loop {
        if *object.get(at)? != b'"' {
            return None;
        }
        let name_end = skip_string(object, at + 1)?;
        let name = &object[at + 1..name_end - 1];
        at = skip_space(object, name_end);
        if *object.get(at)? != b':' {
            return None;
        }
        at = skip_space(object, at + 1);
        let value_end = skip_value(object, at)?;
        if name == key {
            return Some(&object[at..value_end]);
        }
        at = skip_space(object, value_end);
        if *object.get(at)? != b',' {
            return None;
        }
        at = skip_space(object, at + 1);
    }
}

pub fn first(array: &[u8]) -> Option<&[u8]> {
    let mut at = skip_space(array, 0);
    if *array.get(at)? != b'[' {
        return None;
    }
    at = skip_space(array, at + 1);
    Some(&array[at..skip_value(array, at)?])
}

pub fn split(array: &[u8]) -> Option<Vec<&[u8]>> {
    let mut at = skip_space(array, 0);
    if *array.get(at)? != b'[' {
        return None;
    }
    let mut elements = Vec::new();
    at = skip_space(array, at + 1);
    if *array.get(at)? == b']' {
        return Some(elements);
    }
    loop {
        let end = skip_value(array, at)?;
        elements.push(&array[at..end]);
        at = skip_space(array, end);
        match *array.get(at)? {
            b',' => at = skip_space(array, at + 1),
            b']' => return Some(elements),
            _ => return None,
        }
    }
}

pub fn string(value: &[u8]) -> Option<&[u8]> {
    value.strip_prefix(b"\"")?.strip_suffix(b"\"")
}

#[inline]
fn skip_space(bytes: &[u8], mut at: usize) -> usize {
    while let Some(b' ' | b'\t' | b'\n' | b'\r') = bytes.get(at) {
        at += 1;
    }
    at
}

#[inline]
fn skip_string(bytes: &[u8], mut at: usize) -> Option<usize> {
    loop {
        at += memchr2(b'"', b'\\', bytes.get(at..)?)?;
        if bytes[at] == b'"' {
            return Some(at + 1);
        }
        at += 2;
    }
}

fn skip_value(bytes: &[u8], at: usize) -> Option<usize> {
    match *bytes.get(at)? {
        b'"' => skip_string(bytes, at + 1),
        b'{' | b'[' => skip_nested(bytes, at),
        b',' | b'}' | b']' | b':' => None,
        _ => Some(skip_scalar(bytes, at)),
    }
}

fn skip_nested(bytes: &[u8], mut at: usize) -> Option<usize> {
    let mut depth = 0usize;
    loop {
        match *bytes.get(at)? {
            b'"' => {
                at = skip_string(bytes, at + 1)?;
                continue;
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at + 1);
                }
            }
            _ => {}
        }
        at += 1;
    }
}

fn skip_scalar(bytes: &[u8], mut at: usize) -> usize {
    while let Some(byte) = bytes.get(at) {
        if matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
            break;
        }
        at += 1;
    }
    at
}
