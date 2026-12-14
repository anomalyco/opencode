//! How a project icon tile catches the light: settled on the soft candy dome (`Finish::Dome`).

/// How project icons catch the light.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Finish {
    /// Soft candy dome: whisper tile face, curved top glaze, fading 0.5 pt rim, soft light drop.
    #[default]
    Dome,
}

impl Finish {
    pub const ALL: [Finish; 1] = [Finish::Dome];
    pub const NAMES: [&str; 1] = ["Soft candy"];

    pub fn name(self) -> &'static str {
        match self {
            Finish::Dome => Self::NAMES[0],
        }
    }
}
