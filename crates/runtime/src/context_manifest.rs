//! Context injection manifest (roadmap §27 P0): observation only.
//!
//! Every section the system prompt builder emits is recorded with its layer,
//! trust level, byte size and a normalized content hash. Duplicate bodies are
//! *reported*, never suppressed — P0 changes no injected text, it only makes
//! the injection auditable (`hf system-prompt --explain`).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

/// One injected section. `layer` is `T0`/`T1`/`T2`/`T3`; `trust` is one of
/// `system`/`operator`/`project`/`data` (see roadmap §27's layer table).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextSection {
    pub id: String,
    pub layer: &'static str,
    pub trust: &'static str,
    pub bytes: usize,
    pub hash: u64,
}

/// Ordered ledger of everything injected into the system prompt this build.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextManifest {
    pub sections: Vec<ContextSection>,
    pub total_bytes: usize,
    /// Byte size of the copies that repeat an earlier section body. P0 only
    /// quantifies it; the bytes are still injected.
    pub duplicate_bytes: usize,
    /// `(earlier id, later id)` for each body whose normalized hash repeats.
    pub duplicate_pairs: Vec<(String, String)>,
}

impl ContextManifest {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one section. The hash is over trimmed text so whitespace-only
    /// wrapping differences do not hide a duplicate body. Standard-library
    /// `DefaultHasher` keeps this dependency-free.
    pub fn add(
        &mut self,
        id: impl Into<String>,
        body: &str,
        layer: &'static str,
        trust: &'static str,
    ) {
        let id = id.into();
        let hash = hash_body(body);
        let bytes = body.len();
        if let Some(existing) = self.sections.iter().find(|section| section.hash == hash) {
            self.duplicate_bytes += bytes;
            self.duplicate_pairs.push((existing.id.clone(), id.clone()));
        }
        self.total_bytes += bytes;
        self.sections.push(ContextSection {
            id,
            layer,
            trust,
            bytes,
            hash,
        });
    }
}

fn hash_body(body: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    body.trim().hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::ContextManifest;

    #[test]
    fn records_sections_and_flags_identical_content_without_dropping_it() {
        let mut manifest = ContextManifest::new();
        manifest.add("first", "same\n", "T0", "system");
        manifest.add("second", "  same  ", "T1", "data");

        assert_eq!(manifest.sections.len(), 2);
        assert_eq!(manifest.total_bytes, 5 + 8);
        assert_eq!(manifest.sections[0].hash, manifest.sections[1].hash);
        assert_eq!(
            manifest.duplicate_pairs,
            vec![("first".to_string(), "second".to_string())]
        );
        assert_eq!(manifest.duplicate_bytes, 8);
    }
}
