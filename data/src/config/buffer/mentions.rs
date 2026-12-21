use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Mentions {
    pub mode: Mode,
    pub show_bar: bool,
}

impl Default for Mentions {
    fn default() -> Self {
        Self {
            mode: Mode::default(),
            show_bar: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    Implicit,
    Explicit,
}
