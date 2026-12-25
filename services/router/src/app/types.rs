use serde::Deserialize;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[repr(u8)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Agave,
    Cloudbreak,
    Superbank,
}

impl Backend {
    pub const ALL: &'static [Backend] = &[Backend::Agave, Backend::Cloudbreak, Backend::Superbank];
    pub const COUNT: usize = Backend::ALL.len();

    pub fn name(self) -> &'static str {
        match self {
            Backend::Agave => "agave",
            Backend::Cloudbreak => "cloudbreak",
            Backend::Superbank => "superbank",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Hook {
    None,
    Block,
    Transaction,
}

impl Hook {
    pub const COUNT: usize = Hook::Transaction as usize + 1;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Route {
    pub backend: Backend,
    pub hook: Hook,
    pub label: u8,
}
