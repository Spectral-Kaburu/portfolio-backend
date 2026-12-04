use anyhow::Result;
use std::collections::HashMap;
use std::path::Path;

/// Language information with byte count and share.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Language {
    pub name: String,
    pub bytes: u64,
    pub share: f64,
}

/// Map file extensions to language names.
fn extension_map() -> HashMap<&'static str, &'static str> {
    let mut map = HashMap::new();
    // Rust
    map.insert("rs", "Rust");
    // JavaScript/TypeScript
    map.insert("js", "JavaScript");
    map.insert("jsx", "JavaScript");
    map.insert("ts", "TypeScript");
    map.insert("tsx", "TypeScript");
    map.insert("mjs", "JavaScript");
    map.insert("cjs", "JavaScript");
    // Python
    map.insert("py", "Python");
    map.insert("pyw", "Python");
    map.insert("pyi", "Python");
    // Go
    map.insert("go", "Go");
    // Java
    map.insert("java", "Java");
    map.insert("kt", "Kotlin");
    map.insert("scala", "Scala");
    // C/C++
    map.insert("c", "C");
    map.insert("h", "C");
    map.insert("cpp", "C++");
    map.insert("cc", "C++");
    map.insert("cxx", "C++");
    map.insert("hpp", "C++");
    map.insert("hh", "C++");
    // C#
    map.insert("cs", "C#");
    // Ruby
    map.insert("rb", "Ruby");
    // PHP
    map.insert("php", "PHP");
    // Swift
    map.insert("swift", "Swift");
    // Rust-adjacent
    map.insert("toml", "TOML");
    // Web
    map.insert("html", "HTML");
    map.insert("htm", "HTML");
    map.insert("css", "CSS");
    map.insert("scss", "SCSS");
    map.insert("sass", "Sass");
    map.insert("vue", "Vue");
    map.insert("svelte", "Svelte");
    // Shell
    map.insert("sh", "Shell");
    map.insert("bash", "Shell");
    map.insert("zsh", "Shell");
    map.insert("fish", "Shell");
    // Data/Config
    map.insert("json", "JSON");
    map.insert("yaml", "YAML");
    map.insert("yml", "YAML");
    map.insert("xml", "XML");
    map.insert("md", "Markdown");
    map.insert("markdown", "Markdown");
    map.insert("txt", "Text");
    // Lockfiles and build outputs -> Other
    map.insert("lock", "Other");
    map.insert("log", "Other");
    map.insert("out", "Other");
    // Docker
    map.insert("dockerfile", "Dockerfile");
    // SQL
    map.insert("sql", "SQL");
    // Lua
    map.insert("lua", "Lua");
    // R
    map.insert("r", "R");
    map.insert("R", "R");
    // Perl
    map.insert("pl", "Perl");
    map.insert("pm", "Perl");
    // Haskell
    map.insert("hs", "Haskell");
    // OCaml
    map.insert("ml", "OCaml");
    map.insert("mli", "OCaml");
    // F#
    map.insert("fs", "F#");
    map.insert("fsx", "F#");
    // Elm
    map.insert("elm", "Elm");
    // Dart
    map.insert("dart", "Dart");
    // Zig
    map.insert("zig", "Zig");
    // Nim
    map.insert("nim", "Nim");
    // Crystal
    map.insert("cr", "Crystal");
    // Julia
    map.insert("jl", "Julia");
    // V
    map.insert("v", "V");
    // Odin
    map.insert("odin", "Odin");
    // Assembly
    map.insert("asm", "Assembly");
    map.insert("s", "Assembly");
    // Make
    map.insert("mk", "Makefile");
    map.insert("mak", "Makefile");
    // CMake
    map.insert("cmake", "CMake");
    // Bazel
    map.insert("bzl", "Starlark");
    // Terraform
    map.insert("tf", "HCL");
    map.insert("tfvars", "HCL");
    // Nix
    map.insert("nix", "Nix");
    // Protobuf
    map.insert("proto", "Protobuf");
    // GraphQL
    map.insert("graphql", "GraphQL");
    map.insert("gql", "GraphQL");

    map
}

/// Detect languages from tracked files in a git repository.
pub fn detect_languages(repo_path: &Path, tracked_files: &[String]) -> Result<Vec<Language>> {
    let ext_map = extension_map();
    let mut lang_bytes: HashMap<String, u64> = HashMap::new();
    let mut total_bytes: u64 = 0;

    for file in tracked_files {
        let path = repo_path.join(file);
        if let Ok(metadata) = std::fs::metadata(&path) {
            let size = metadata.len();
            // Get extension
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();

            // Unmapped extensions become "Other", which digest.rs's
            // EXCLUDED_LANGUAGES drops: an unknown extension must not
            // enter the AI-visible language mix.
            let lang = ext_map.get(ext.as_str()).unwrap_or(&"Other");
            *lang_bytes.entry(lang.to_string()).or_insert(0) += size;
            total_bytes += size;
        }
    }

    // Convert to sorted vector
    let mut languages: Vec<Language> = lang_bytes
        .into_iter()
        .map(|(name, bytes)| Language {
            name,
            bytes,
            share: if total_bytes > 0 {
                bytes as f64 / total_bytes as f64
            } else {
                0.0
            },
        })
        .collect();

    // Sort by bytes descending
    languages.sort_by_key(|a| std::cmp::Reverse(a.bytes));

    Ok(languages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// A repo where the unknown-extension file is by far the largest. If an
    /// unmapped extension mapped to a name outside the digest's exclusion
    /// set (an earlier round mapped it to `"Unknown"`), its bytes would top
    /// the language mix and renormalize the shares away from the real code.
    #[test]
    fn test_unknown_extension_is_reported_as_other() {
        let dir = tempdir().unwrap().path().join("pe-languages-unknown");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.weirdext"), "x".repeat(10_000)).unwrap();
        std::fs::write(dir.join("b.rs"), "x".repeat(10)).unwrap();

        let langs =
            detect_languages(&dir, &["a.weirdext".to_string(), "b.rs".to_string()]).unwrap();

        // The unknown extension never takes a language name of its own.
        assert!(
            !langs.iter().any(|l| l.name != "Other" && l.name != "Rust"),
            "only Rust and Other are expected, got {:?}",
            langs.iter().map(|l| l.name.clone()).collect::<Vec<_>>()
        );

        // Rust is still present and correctly sized, so real code is kept.
        let rust = langs.iter().find(|l| l.name == "Rust").expect("Rust kept");
        assert_eq!(rust.bytes, 10);

        // "Other" is in digest.rs's EXCLUDED_LANGUAGES, so it can never reach
        // the AI-visible top-three or the renormalized shares.
        let other = langs
            .iter()
            .find(|l| l.name == "Other")
            .expect("Other kept");
        assert_eq!(other.bytes, 10_000);
        // Shares are of the raw total here; digest.rs does the renormalising.
        let total: u64 = langs.iter().map(|l| l.bytes).sum();
        assert!((other.share - other.bytes as f64 / total as f64).abs() < 1e-12);
    }

    /// A file with no extension at all (e.g. a Makefile or Dockerfile without
    /// a dot) must not be dropped silently nor mislabelled.
    #[test]
    fn test_extensionless_file_maps_to_other() {
        let dir = tempdir().unwrap().path().join("pe-languages-noext");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("LICENSE"), "x".repeat(100)).unwrap();

        let langs = detect_languages(&dir, &["LICENSE".to_string()]).unwrap();
        assert_eq!(langs.len(), 1);
        assert_eq!(langs[0].name, "Other");
    }

    /// Excluded-but-known languages (Markdown, JSON, TOML) must keep their
    /// real names here — `digest.rs` decides what the AI may see; this module
    /// only reports what is on disk.
    #[test]
    fn test_known_languages_keep_their_names() {
        let dir = tempdir().unwrap().path().join("pe-languages-known");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["a.rs", "b.md", "c.json", "d.py"] {
            std::fs::write(dir.join(f), "x".repeat(10)).unwrap();
        }

        let langs = detect_languages(
            &dir,
            &[
                "a.rs".to_string(),
                "b.md".to_string(),
                "c.json".to_string(),
                "d.py".to_string(),
            ],
        )
        .unwrap();

        let names: Vec<&str> = langs.iter().map(|l| l.name.as_str()).collect();
        // All four files are the same size, so the sort is by bytes and equal
        // bytes keep whatever order HashMap iteration produced: assert the
        // set of names, not their order.
        for expected in ["Rust", "Python", "Markdown", "JSON"] {
            assert!(names.contains(&expected), "{} should be reported", expected);
        }
    }

    /// An empty repo (no tracked files) yields no languages, not a panic on a
    /// zero-byte division.
    #[test]
    fn test_no_files_yields_no_languages() {
        let dir = tempdir().unwrap();
        let langs = detect_languages(dir.path(), &[]).unwrap();
        assert!(langs.is_empty());
    }
}
