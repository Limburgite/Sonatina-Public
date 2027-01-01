//! The model that writes lyrics: the only place in the program that names
//! its file, its size and its checksum. The package scripts have the same
//! three in `scripts/lyric_model.json`; a test compares them.

use std::path::{Path, PathBuf};

/// How a model is told who speaks: before a request, between a request and
/// its answer, after an answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Turns { pub user: &'static str, pub model: &'static str, pub end: &'static str }

#[derive(Debug, PartialEq)]
pub(crate) struct Model {
    pub file: &'static str,
    pub size: u64,
    /// Lowercase hex. Read in full only when nothing usable comes from it.
    pub sha256: &'static str,
    pub turns: Turns,
    /// A theme in another language has to be translated for it first.
    pub translates: bool,
    /// Its layers, for giving a graphics card only some of them. 0: always
    /// on the processor.
    pub layers: u32,
    /// Graphics memory in MiB with all layers on the card, and with none
    /// (the card then only helps with reading the request), as measured.
    pub card_whole: u64,
    pub card_least: u64,
    /// Free memory in MiB that allows a second copy in the order the
    /// processor likes best (3 s faster).
    pub memory: u64,
}

/// What it is called on the about page.
pub(crate) const NAME: &str = "Gemma 4 E4B (Google)";

/// Gemma 4 E4B in 4 bits (Google's weights trained for it), Apache-2.0.
pub(crate) const MODEL: Model = Model {
    file: "gemma-4-E4B-it-qat-UD-Q4_K_XL.gguf",
    size: 4_215_695_776,
    sha256: "df0fd4ee07072c607c29a0a1cb4f98918426cca12f45a2776bdd6ee6d09a4de3",
    turns: Turns { user: "<|turn>user\n", model: "<turn|>\n<|turn>model\n", end: "<turn|>\n" },
    translates: false,
    layers: 42,
    card_whole: 2900,
    card_least: 650,
    memory: 7000,
};

/// What earlier packages had. Used only where the new file is missing.
pub(crate) const EARLIER: Model = Model {
    file: "Spark-X2.6-1.7B-Q8_0.gguf",
    size: 1_820_113_440,
    sha256: "",
    turns: Turns { user: "<｜start▁of▁sentence｜><|User|>", model: "<｜end▁of▁sentence｜><｜start▁of▁sentence｜><|Bot|></think>", end: "<｜end▁of▁sentence｜>" },
    translates: true,
    layers: 0,
    card_whole: 0,
    card_least: 0,
    memory: 3500,
};

impl Model {
    /// The file in `dir`, whole as far as its size tells.
    pub(crate) fn in_dir(&self, dir: &Path) -> Option<PathBuf> {
        let path = dir.join(self.file);
        path.metadata().is_ok_and(|m| m.is_file() && m.len() == self.size).then_some(path)
    }

    /// Whether a file of any place is the earlier model, by its name.
    pub(crate) fn is_earlier(path: &Path) -> bool {
        path.file_name().is_some_and(|name| name.to_string_lossy().to_lowercase().starts_with("spark"))
    }
}
