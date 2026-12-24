use std::fmt::{Display, Formatter};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoggerTitle {
    AppStarting,
    AppListening,
    AppStopping,

    UpstreamFailed,

    HeadStreamStarted,
    HeadStreamEnded,
}

impl Display for LoggerTitle {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
