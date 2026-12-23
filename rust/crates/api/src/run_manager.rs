//! Server-side resumable and background run manager.

#[derive(Default)]
pub struct RunManager {
    _private: (),
}

impl RunManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_count(&self) -> usize {
        0
    }
}
