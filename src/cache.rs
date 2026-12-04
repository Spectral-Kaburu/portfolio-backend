//! Cache module - caching logic for AI responses.
//!
//! RUST NOTE: Uses SHA-256 for stable, cross-platform hashes.
//! Cache key = hash(redacted_digest + prompt_version + model).
//!
//! The cache is file-based: each entry is a JSON file named by the cache key.
//! This makes it simple, portable, and inspectable.

use anyhow::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Cache entry for enriched output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheEntry {
    pub output: String, // JSON string of validated output
    pub hit: bool,
}

/// Cache for AI responses.
pub struct Cache {
    cache_dir: PathBuf,
}

impl Cache {
    /// Create or open a cache at `cache_path`.
    pub fn new(cache_path: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(cache_path).with_context(|| {
            format!(
                "Failed to create cache directory at {}",
                cache_path.display()
            )
        })?;
        Ok(Self {
            cache_dir: cache_path.to_path_buf(),
        })
    }

    /// Get cached entry by key.
    pub fn get(&self, key: &str) -> Option<CacheEntry> {
        let entry_path = self.entry_path(key);
        if !entry_path.exists() {
            return None;
        }
        let content = std::fs::read_to_string(&entry_path).ok()?;
        let mut entry: CacheEntry = serde_json::from_str(&content).ok()?;
        entry.hit = true;
        Some(entry)
    }

    /// Set cached entry.
    pub fn set(&mut self, key: String, entry: CacheEntry) -> anyhow::Result<()> {
        let entry_path = self.entry_path(&key);
        let content = serde_json::to_string(&entry).context("Failed to serialize cache entry")?;
        // Atomic write: write to temp file, then rename
        let temp_path = entry_path.with_extension("tmp");
        std::fs::write(&temp_path, content).with_context(|| {
            format!("Failed to write cache temp file at {}", temp_path.display())
        })?;
        std::fs::rename(&temp_path, &entry_path)
            .with_context(|| format!("Failed to rename cache file to {}", entry_path.display()))?;
        Ok(())
    }

    /// Generate cache key from digest + prompt_version + model.
    pub fn make_key(digest: &str, prompt_version: &str, model: &str) -> String {
        let mut hasher = Sha256::new();
        // RUST NOTE: length-prefixing each byte string keeps field boundaries
        // unambiguous even when a field contains a delimiter such as `|`.
        for part in [digest, prompt_version, model] {
            hasher.update((part.len() as u64).to_be_bytes());
            hasher.update(part.as_bytes());
        }
        format!("{:x}", hasher.finalize())
    }

    fn entry_path(&self, key: &str) -> PathBuf {
        self.cache_dir.join(format!("{}.json", key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_make_key_stable() {
        let key1 = Cache::make_key("digest", "v1", "model-a");
        let key2 = Cache::make_key("digest", "v1", "model-a");
        assert_eq!(key1, key2);
        assert_eq!(key1.len(), 64); // sha256 hex = 64 chars
    }

    #[test]
    fn test_make_key_different_inputs() {
        let key1 = Cache::make_key("digest", "v1", "model-a");
        let key2 = Cache::make_key("digest", "v2", "model-a");
        let key3 = Cache::make_key("digest", "v1", "model-b");
        assert_ne!(key1, key2);
        assert_ne!(key1, key3);
    }

    #[test]
    fn test_make_key_cannot_collide_on_field_boundaries() {
        let left = Cache::make_key("a|b", "c", "d");
        let right = Cache::make_key("a", "b|c", "d");
        assert_ne!(left, right);
    }

    #[test]
    fn test_cache_roundtrip() {
        let dir = tempdir().unwrap();
        let mut cache = Cache::new(dir.path()).unwrap();

        let key = Cache::make_key("test digest", "v1", "test-model");
        let entry = CacheEntry {
            output: r#"{"overview": "test"}"#.to_string(),
            hit: false,
        };

        // Miss on empty cache
        assert!(cache.get(&key).is_none());

        // Set and get
        cache.set(key.clone(), entry.clone()).unwrap();
        let retrieved = cache.get(&key).unwrap();
        assert_eq!(retrieved.output, entry.output);
        assert!(retrieved.hit);

        // Persists across new Cache instance
        let cache2 = Cache::new(dir.path()).unwrap();
        let retrieved2 = cache2.get(&key).unwrap();
        assert_eq!(retrieved2.output, entry.output);
        assert!(retrieved2.hit);
    }

    #[test]
    fn test_cache_atomic_write() {
        let dir = tempdir().unwrap();
        let mut cache = Cache::new(dir.path()).unwrap();

        let key = Cache::make_key("digest", "v1", "model");
        let entry = CacheEntry {
            output: "data".to_string(),
            hit: false,
        };
        cache.set(key.clone(), entry).unwrap();

        // File should exist and be valid JSON
        let entry_path = cache.entry_path(&key);
        assert!(entry_path.exists());
        let content = std::fs::read_to_string(&entry_path).unwrap();
        let _: CacheEntry = serde_json::from_str(&content).unwrap();
    }

    /// A cached response really does persist to disk as one file per key, so
    /// a second `enrich`/`review run` on unchanged input hits the cache
    /// instead of re-sending the request (M3 acceptance criterion 15).
    #[test]
    fn test_cache_persists_as_one_file_per_key() {
        let dir = tempdir().unwrap();
        let mut cache = Cache::new(dir.path()).unwrap();

        let key = Cache::make_key("digest text", "1.0", "model-a");
        cache
            .set(
                key.clone(),
                CacheEntry {
                    output: "{\"ok\":true}".to_string(),
                    hit: false,
                },
            )
            .unwrap();

        // The entry is a JSON file named by the key: inspectable and portable,
        // not a binary blob.
        let path = cache.entry_path(&key);
        assert!(path.exists(), "entry must be written to {}", path.display());
        assert!(
            std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .all(|e| e.path().extension().is_some_and(|x| x == "json")),
            "only JSON entry files belong in the cache dir"
        );
    }

    /// Every part of the key must change the key: the text, the prompt
    /// version and the model. If any one were ignored, an edited prompt or a
    /// switched model would silently reuse the previous answer.
    #[test]
    fn test_cache_key_changes_with_each_component() {
        let base = Cache::make_key("digest", "1.0", "model-a");
        assert_ne!(
            base,
            Cache::make_key("digest edited", "1.0", "model-a"),
            "changed text must invalidate"
        );
        assert_ne!(
            base,
            Cache::make_key("digest", "2.0", "model-a"),
            "changed prompt version must invalidate"
        );
        assert_ne!(
            base,
            Cache::make_key("digest", "1.0", "model-b"),
            "changed model must invalidate"
        );
    }

    /// The key file name must not let a digest's content choose a directory:
    /// a digest is attacker-adjacent text, and a hex digest cannot contain a
    /// path separator, so the entry stays inside the cache dir.
    #[test]
    fn test_cache_key_never_escapes_the_cache_dir() {
        let dir = tempdir().unwrap();
        let cache = Cache::new(dir.path()).unwrap();
        // Deliberately nasty input: the key must stay a hex digest.
        let key = Cache::make_key("../../etc/passwd", "1.0", "m");
        assert!(key.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(cache.entry_path(&key).starts_with(dir.path()));
    }

    /// A corrupt or unreadable entry file is a miss, not a panic: the caller
    /// then simply re-sends the request.
    #[test]
    fn test_cache_corrupt_entry_is_a_miss() {
        let dir = tempdir().unwrap();
        let cache = Cache::new(dir.path()).unwrap();
        let key = Cache::make_key("digest", "1.0", "model-a");
        std::fs::write(cache.entry_path(&key), "{ not json").unwrap();
        assert!(cache.get(&key).is_none(), "garbage must read as a miss");
    }
}
