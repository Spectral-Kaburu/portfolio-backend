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
        hasher.update(digest.as_bytes());
        hasher.update(b"|");
        hasher.update(prompt_version.as_bytes());
        hasher.update(b"|");
        hasher.update(model.as_bytes());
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
}
