//! The Clang configuration files a probe's resolved tokens depend on.
//!
//! `clang -###` prints each configuration file it loads and its
//! `InstalledDir`. A file's contents, a file a configuration file includes
//! with `@name`, or a new `*.cfg` file beside one the driver searched all
//! change the tokens, and none of them is in the probe key: the key is
//! derived before the driver runs, and which files it will load is only
//! known from its output. A record therefore stores what it read and is
//! checked against the files before it is served.

use deser::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const MAX_FILES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ConfigInputs {
    files: Vec<String>,
    dirs: Vec<String>,
    digest: String,
}

impl ConfigInputs {
    /// Read the loaded configuration files and search directories from the
    /// driver's `-###` stderr, or `None` for a driver that names neither.
    pub(crate) fn from_driver_output(stderr: &str) -> std::io::Result<Option<Self>> {
        let mut files: Vec<PathBuf> = Vec::new();
        let mut dirs: Vec<PathBuf> = Vec::new();
        for line in stderr.lines() {
            if let Some(file) = line.strip_prefix("Configuration file: ") {
                let file = PathBuf::from(file.trim_end());
                dirs.extend(file.parent().map(Path::to_path_buf));
                files.push(file);
            } else if let Some(dir) = line.strip_prefix("InstalledDir: ") {
                dirs.push(PathBuf::from(dir.trim_end()));
            }
        }
        if files.is_empty() && dirs.is_empty() {
            return Ok(None);
        }
        let mut seen: BTreeSet<PathBuf> = files.iter().cloned().collect();
        let mut pending = files;
        while let Some(file) = pending.pop() {
            for include in direct_includes(&file)? {
                if seen.len() < MAX_FILES && seen.insert(include.clone()) {
                    pending.push(include);
                }
            }
        }
        let files: Vec<String> = seen.iter().map(path_text).collect::<std::io::Result<_>>()?;
        dirs.sort();
        dirs.dedup();
        let dirs: Vec<String> = dirs.iter().map(path_text).collect::<std::io::Result<_>>()?;
        let digest = fingerprint(&files, &dirs);
        Ok(Some(Self { files, dirs, digest }))
    }

    /// The files loaded, each with the files it includes.
    pub(crate) fn files(&self) -> &[String] {
        &self.files
    }

    pub(crate) fn is_current(&self) -> bool {
        fingerprint(&self.files, &self.dirs) == self.digest
    }
}

fn path_text(path: &PathBuf) -> std::io::Result<String> {
    path.to_str().map(str::to_owned)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "configuration path is not UTF-8"))
}

/// The `@name` includes of one configuration file; a relative name is
/// taken from the including file's directory.
fn direct_includes(file: &Path) -> std::io::Result<Vec<PathBuf>> {
    let base = file.parent().unwrap_or(Path::new(""));
    let words = match words(file) {
        Ok(words) => words,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    Ok(words
        .iter()
        .filter_map(|token| token.strip_prefix('@').map(|name| base.join(name)))
        .collect())
}

pub(crate) fn config_file_flags(file: &Path) -> std::io::Result<Vec<String>> {
    let bytes = std::fs::read(file)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    Ok(text.lines().flat_map(tokens).collect())
}

fn words(file: &Path) -> std::io::Result<Vec<String>> {
    let text = std::fs::read(file)?;
    let mut words = Vec::new();
    for line in text.split(|byte| *byte == b'\n') {
        match std::str::from_utf8(line) {
            Ok(line) => words.extend(tokens(line)),
            Err(err) => {
                let decoded = String::from_utf8_lossy(line);
                let line_words = tokens(&decoded);
                if line_words.iter().any(|word| word.contains('\u{fffd}')) {
                    return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, err));
                }
                words.extend(line_words);
            }
        }
    }
    Ok(words)
}

/// Whitespace-separated words of one configuration line, honouring quotes
/// and stopping at a `#` comment.
fn tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '#') if !started => break,
            (None, c) if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (Some(q), c) if c == q => quote = None,
            (_, '\\') => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    started = true;
                }
            }
            (_, c) => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(current);
    }
    out
}

fn fingerprint(files: &[String], dirs: &[String]) -> String {
    let mut hasher = blake3::Hasher::new();
    for dir in dirs {
        hasher.update(b"dir\0");
        hasher.update(dir.as_bytes());
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().is_some_and(|ext| ext == "cfg"))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        for path in names {
            hasher.update(b"cfg\0");
            fold_file(&mut hasher, &path);
        }
    }
    for file in files {
        hasher.update(b"file\0");
        fold_file(&mut hasher, Path::new(file));
    }
    hasher.finalize().to_hex().to_string()
}

fn fold_file(hasher: &mut blake3::Hasher, path: &Path) {
    hasher.update(path.as_os_str().as_encoded_bytes());
    match std::fs::read(path) {
        Ok(bytes) => {
            hasher.update(b"\0present\0");
            hasher.update(blake3::hash(&bytes).as_bytes());
        }
        Err(_) => {
            hasher.update(b"\0absent\0");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(dir: &Path, cfg: &str) -> String {
        format!(
            "Alpine clang version 23\nInstalledDir: {}\nConfiguration file: {}\n \"clang\" \"-cc1\"\n",
            dir.display(),
            dir.join(cfg).display()
        )
    }

    #[test]
    fn a_driver_that_names_no_config_has_no_inputs() {
        assert_eq!(ConfigInputs::from_driver_output("gcc version 15\n \"cc1\"\n").unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_include_names_do_not_alias_replacement_character_paths() {
        use std::os::unix::ffi::OsStrExt;
        let root = tempfile::tempdir().unwrap();
        let flags = root.path().join("flags.cfg");
        let included = root.path().join(std::ffi::OsStr::from_bytes(b"include\xff.txt"));
        std::fs::write(&flags, b"@include\xff.txt\n").unwrap();
        std::fs::write(&included, "-DFIRST\n").unwrap();
        std::fs::write(root.path().join("include\u{fffd}.txt"), "-DDECOY\n").unwrap();
        for content in ["-DFIRST\n", "-DSECOND\n"] {
            std::fs::write(&included, content).unwrap();
            assert!(ConfigInputs::from_driver_output(&output(root.path(), "flags.cfg")).is_err());
        }
        std::fs::write(&flags, b"-DOK # comment \xff\n").unwrap();
        assert!(ConfigInputs::from_driver_output(&output(root.path(), "flags.cfg")).unwrap().is_some());
    }

    #[test]
    fn contents_includes_and_new_siblings_move_the_digest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("flags.cfg"), "# note\n-O2 @inc/more.txt \"@quoted dir/x.txt\"\n").unwrap();
        std::fs::create_dir(dir.path().join("inc")).unwrap();
        std::fs::write(dir.path().join("inc/more.txt"), "-DONE\n").unwrap();
        let inputs = ConfigInputs::from_driver_output(&output(dir.path(), "flags.cfg")).unwrap().unwrap();
        assert!(inputs.is_current());
        assert!(inputs.files.iter().any(|f| f.ends_with("inc/more.txt")));
        assert!(inputs.files.iter().any(|f| f.ends_with("quoted dir/x.txt")));

        std::fs::write(dir.path().join("inc/more.txt"), "-DTWO\n").unwrap();
        assert!(!inputs.is_current(), "an included file changed");
        std::fs::write(dir.path().join("inc/more.txt"), "-DONE\n").unwrap();
        assert!(inputs.is_current());

        std::fs::create_dir(dir.path().join("quoted dir")).unwrap();
        std::fs::write(dir.path().join("quoted dir/x.txt"), "-DNEW\n").unwrap();
        assert!(!inputs.is_current(), "a missing include appeared");
        std::fs::remove_dir_all(dir.path().join("quoted dir")).unwrap();
        assert!(inputs.is_current());

        std::fs::write(dir.path().join("x86_64-linux-clang.cfg"), "-DSIBLING\n").unwrap();
        assert!(!inputs.is_current(), "a new *.cfg joined a searched directory");
    }

    #[test]
    fn config_comments_and_quotes_are_tokenized() {
        assert_eq!(tokens("-a  'b c' \"d e\" f\\ g # tail @x"), ["-a", "b c", "d e", "f g"]);
        assert_eq!(tokens("# @x"), Vec::<String>::new());
        assert_eq!(tokens("@inc.cfg"), ["@inc.cfg"]);
    }
}
