//! Where a unit's includes find their files.
//!
//! The files a compile read, unchanged, are what the next compile reads only
//! while every include still finds the same one. A header that appears in a
//! directory searched earlier, a link that points elsewhere, a directory that
//! appears: each changes what is read and leaves every read file as it was.
//!
//! So each include written in a file that was read is searched for again, by
//! the name it was written with, from the directory of the file that holds it,
//! through the directories the compiler itself lists. The digest of what each
//! search finds stands beside the record of the read set.
//!
//! Some directives do not say what they include (`#include CONFIG_H`), and a
//! configuration file can add an include that nothing here sees. Then the
//! names are guessed: every header name a macro is defined as, and for each
//! file every name it could have been found under.

use super::*;

/// One `#include`, `#include_next` or `#import` with a literal name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, deser::Serialize, deser::Deserialize)]
pub(super) struct CcInclude {
    pub(super) name: String,
    /// `"name"`, searched from the including file's directory first.
    pub(super) quoted: bool,
    /// `#include_next`, searched from behind the including file's directory.
    pub(super) next: bool,
}

/// The include directive that `directive` opens, or the header name that it
/// defines a macro as. `after` is the text behind the directive's name.
pub(super) fn cc_scan_include(directive: &[u8], text: &[u8], after: usize, scan: &mut CcHeaderProbeScan) {
    scan.once_elsewhere |= directive == b"import";
    match directive {
        b"pragma" => {
            let word = cc_skip_probe_trivia(text, after);
            scan.once |= &text[word..cc_word_end(text, word)] == b"once";
        }
        b"include" | b"include_next" | b"import" => match cc_header_name(&text[cc_skip_probe_trivia(text, after)..]) {
            Some(include) => scan.includes.push(CcInclude { next: directive == b"include_next", ..include }),
            None => scan.computed = true,
        },
        b"define" => {
            let name = cc_skip_probe_trivia(text, after);
            let value = cc_skip_probe_trivia(text, cc_word_end(text, name));
            scan.defined.extend(cc_header_name(&text[value..]));
        }
        _ => {}
    }
}

/// The `<name>` or `"name"` that `text` starts with.
fn cc_header_name(text: &[u8]) -> Option<CcInclude> {
    let close = match text.first()? {
        b'<' => b'>',
        b'"' => b'"',
        _ => return None,
    };
    let end = memchr::memchr2(close, b'\n', &text[1..]).filter(|&end| text[1 + end] == close && end > 0)?;
    let name = std::str::from_utf8(&text[1..=end]).ok()?;
    Some(CcInclude { name: name.to_string(), quoted: close == b'"', next: false })
}

/// A directory the compiler searches.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CcSearchDir {
    path: String,
    /// `Name/Header.h` is `Name.framework/Headers/Header.h` here.
    framework: bool,
}

/// Every directory searched for headers, in the order GCC and Clang search
/// them. A directory named twice stays in both places, see
/// [`CcUnitListings::repeated`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct CcSearchPath {
    dirs: Vec<CcSearchDir>,
    cwd: String,
    /// `<name>` starts here; the ones before are for `"name"` alone.
    angled: usize,
    /// The system directories start here.
    system: usize,
    /// These are all the places the compiler looks in. Not so for a compiler
    /// that prints no list, and under a virtual file system, a header map or
    /// a directory relative to the sysroot.
    pub(super) complete: bool,
}

impl CcSearchPath {
    pub(super) fn of(parsed: &CcArgs, resolved: Option<&crate::probe::ResolvedConfig>) -> Result<Self> {
        let cwd = parsed.invocation_env.cwd().context("cc invocation has no working directory")?;
        let asked = resolved.and_then(|resolved| resolved.include_dirs.as_ref());
        let usual = crate::probe::IncludeOrder::default();
        let order = asked.unwrap_or(&usual);
        // Under this Clang searches the directories of every including file.
        let nested_quotes = resolved
            .into_iter()
            .flat_map(|resolved| resolved.resolved_tokens.iter().flatten())
            .any(|token| token == "-fms-compatibility");
        // `-isystem=DIR` is `DIR` in the sysroot to GCC and `=DIR` to Clang.
        let rooted = parsed
            .rest
            .iter()
            .any(|arg| ["-iquote=", "-isystem=", "-idirafter="].iter().any(|flag| arg.starts_with(flag)));
        let overlaid = parsed.rest.iter().any(|arg| arg == "-ivfsoverlay");
        let named = |name: &str| match name {
            "-I" => parsed.includes.clone(),
            flag if flag.starts_with('-') => {
                cc_flag_dir_values(&parsed.rest, flag).into_iter().map(PathBuf::from).collect()
            }
            name => parsed
                .invocation_env
                .var_os(name)
                .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
                .unwrap_or_default(),
        };
        let unusable = |dir: &PathBuf| {
            let spelled = dir.to_string_lossy();
            spelled.starts_with('=')
                || spelled.starts_with("$SYSROOT")
                || dir.extension().is_some_and(|extension| extension == "hmap")
        };
        let mut complete = asked.is_some() && !nested_quotes && !rooted && !overlaid;
        let dir = |path: &Path, framework| CcSearchDir {
            path: cc_plain_path(&absolutize_path(cwd, path).to_string_lossy()),
            framework,
        };
        let (mut dirs, mut angled, mut system) = (Vec::new(), 0, 0);
        for (position, searched) in order.searched.iter().enumerate() {
            if position == order.angled {
                angled = dirs.len();
            }
            match searched {
                crate::probe::Searched::Dir(path) => dirs.push(dir(Path::new(path), false)),
                crate::probe::Searched::Framework(path) => dirs.push(dir(Path::new(path), true)),
                crate::probe::Searched::Named(name) => {
                    let named = named(name);
                    complete &= !named.iter().any(unusable);
                    dirs.extend(named.iter().map(|path| dir(path, false)));
                    // The last of the user directories.
                    if name == "CPATH" {
                        system = dirs.len();
                    }
                }
            }
        }
        Ok(Self { dirs, cwd: dir(cwd, false).path, angled, system, complete })
    }
}

/// What stands behind each directory searched: a directory that is moved in or
/// a link that is pointed elsewhere, there or further up, changes it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct CcSearchedPlaces(Vec<Option<(u64, u64)>>);

impl CcSearchPath {
    pub(super) fn fold(&self, hasher: &mut blake3::Hasher) {
        hasher.update(&(self.angled as u64).to_le_bytes());
        hasher.update(&(self.system as u64).to_le_bytes());
        fold_cc_memo_field(hasher, b"cwd", self.cwd.as_bytes());
        for dir in &self.dirs {
            fold_cc_memo_field(hasher, if dir.framework { b"framework" } else { b"dir" }, dir.path.as_bytes());
        }
    }

    pub(super) fn places(&self) -> CcSearchedPlaces {
        use std::os::unix::fs::MetadataExt as _;
        let place = |dir: &CcSearchDir| fs::metadata(&dir.path).ok().map(|found| (found.dev(), found.ino()));
        CcSearchedPlaces(self.dirs.iter().map(place).collect())
    }
}

/// `path` without empty and `.` components. `..` stays: what it leads to
/// depends on links. Names are compared as text, because every include is held
/// against every directory.
fn cc_plain_path(path: &str) -> String {
    if !path.contains("//") && !path.contains("/.") && !path.starts_with("./") && !path.ends_with('/') {
        return path.to_string();
    }
    // `components` keeps a `.` in front.
    let parts = Path::new(path).components().filter(|part| *part != std::path::Component::CurDir);
    parts.collect::<PathBuf>().to_string_lossy().into_owned()
}

/// Which of the places that have a name count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CcPlaces {
    /// Up to the first file that was read, which is the one a plain include
    /// takes. A name that finds none was not taken in this unit.
    ToFirstRead,
    /// Up to the last file that was read, for an include that starts behind
    /// one of them.
    ToLastRead,
    /// All of them, for a guess that finds a file that was read.
    All,
    /// All of them, whatever they are.
    Always,
}

/// A name to search for, and where to begin.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CcSearchedName {
    /// The directories of the files that include it, mapped: the order of the
    /// names is the same on every checkout.
    beside: String,
    /// The name as the digest says it: an absolute one is mapped.
    label: String,
    quoted: bool,
    name: String,
    places: CcPlaces,
    own: Vec<String>,
}

/// The includes of a unit, ready to be searched for.
#[derive(Clone)]
pub(super) struct CcUnitIncludes {
    path: CcSearchPath,
    /// Sorted, each once.
    names: Vec<CcSearchedName>,
    /// Every file read, plain and as the key names it.
    read: Vec<(String, String)>,
    by_path: rustc_hash::FxHashMap<String, usize>,
    /// A record names its files through the maps, and a root spelled another
    /// way (a base dir through `..`) gives them another spelling here.
    by_mapped: rustc_hash::FxHashMap<String, usize>,
    by_file_name: rustc_hash::FxHashMap<String, Vec<usize>>,
    name_maps: Vec<CcPrefixMap>,
    /// The directories of the files read, for a name whose including file is
    /// not known.
    read_dirs: Vec<String>,
    /// Some include directive does not say what it includes.
    computed: bool,
    /// Which files need no include to explain them.
    given: Vec<bool>,
    /// The compiler may be GCC. It reads `name.gch` in place of `name`, and
    /// can name a file that was read by its real path.
    gnu: bool,
    /// The files read that can be ones that are read once, and what each holds.
    once: rustc_hash::FxHashMap<String, String>,
    /// Sorted, each once.
    probes: Vec<CcSearchedName>,
}

/// What an include search found.
pub(super) struct CcIncludeSearch {
    /// Of everything found: a record of the read set holds while this does.
    pub(super) digest: String,
    /// Of what `__has_include` found, and which names lead to one file that is
    /// read once, or `None` without either. Only this is part of the key.
    /// Under the same flags, files that are all there and all read are found
    /// by the same includes, so the read set already says where each header
    /// came from; it says neither of these.
    pub(super) availability: Option<String>,
    /// The directories looked at, when all of them can vouch for their
    /// listings.
    pub(super) stamps: Option<CcListingStamps>,
    /// What was looked at beyond the listings, which can't tell a header from
    /// a directory or a link to nothing.
    behind: Vec<(String, CcBehind)>,
    /// The twins found and the files that were read in their place.
    twins: Vec<(PathBuf, CcDirectoryState)>,
    /// Files that are there and come before one that the compile read, each
    /// with the name that finds it. The compile did not read them.
    pub(super) passed_over: Vec<(String, String)>,
}

impl CcIncludeSearch {
    /// Of a unit whose includes are not known: what its directories hold.
    pub(super) fn walked(digest: String) -> Self {
        Self {
            availability: Some(digest.clone()),
            digest,
            stamps: None,
            behind: Vec::new(),
            twins: Vec::new(),
            passed_over: Vec::new(),
        }
    }

    /// Whether a new search would certainly find the same.
    pub(super) fn still_holds(&self) -> bool {
        self.stamps.as_ref().is_some_and(|stamps| stamps.iter().all(|(dir, stamp)| stamp.holds(dir)))
            && self.behind.iter().all(|(path, then)| cc_behind(path) == *then)
            && self.twins.iter().all(|(path, then)| CcDirectoryState::read(path).ok().flatten().as_ref() == Some(then))
    }

    /// Flag the files that were passed over and are newer than this
    /// invocation. One that appeared after the compile or the preprocessor
    /// looked can hide what it read, and the search recorded here would say
    /// that it was seen. A header moved in with its directory keeps its own
    /// times, so the directories in its name count too.
    pub(super) fn note_new(&self, file_hasher: &crate::cache_key::FileHasher<'_>) {
        for (path, name) in &self.passed_over {
            let parts = if name.starts_with('/') { 1 } else { name.split('/').filter(|part| *part != "..").count() };
            for path in Path::new(path).ancestors().take(parts) {
                for metadata in [fs::symlink_metadata(path), fs::metadata(path)].into_iter().flatten() {
                    file_hasher.note_too_new(&crate::cache_key::FileFingerprint::from_metadata(path, &metadata));
                }
            }
        }
    }
}

/// The device and inode behind a name, and whether that is a directory. `None`
/// when the name leads nowhere.
type CcBehind = Option<(u64, u64, bool)>;

fn cc_behind(path: &str) -> CcBehind {
    use std::os::unix::fs::MetadataExt as _;
    let found = fs::metadata(path).ok()?;
    Some((found.dev(), found.ino(), found.is_dir()))
}

fn cc_file_state(path: &str) -> Option<CcDirectoryState> {
    CcDirectoryState::read(Path::new(path)).ok().flatten()
}

/// The size and the second of a file, by which GCC first compares two that may
/// be one.
fn cc_seen_by_gcc(state: &CcDirectoryState) -> (u64, i64) {
    (state.size, state.mtime_ns.div_euclid(1_000_000_000))
}

/// A file that a name finds somewhere in the search order.
struct CcFound {
    /// Its place: the directories of the including file, then the others.
    at: usize,
    /// GCC has a precompiled header for the name here. There may be no file
    /// beside it.
    gch: bool,
    file: Option<CcCandidate>,
}

struct CcCandidate {
    path: String,
    /// Which of the files read this is, or stands for.
    read: Option<usize>,
    how: CcRead,
    /// Clang drops a link to a directory that it searches further back, and
    /// what it reads there is no file read through the link. This is the file
    /// that the link leads to.
    dropped: Option<usize>,
}

/// How a file is known to be one that was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CcRead {
    /// By its name.
    Named,
    /// Only by its real path.
    Linked,
    /// GCC takes a file of the same size, time (in seconds) and bytes for the
    /// one that asked to be read once, and passes it by. No list of what was
    /// read names it.
    Twin,
}

/// The last part of a name.
struct CcHeaderFile<'a> {
    name: &'a str,
    /// The precompiled header that GCC takes in its place.
    gch: Option<String>,
}

impl<'a> CcHeaderFile<'a> {
    fn new(name: &'a str, gnu: bool) -> Self {
        Self { name, gch: gnu.then(|| format!("{name}.gch")) }
    }
}

impl CcFound {
    fn read(&self) -> Option<usize> {
        self.file.as_ref()?.read
    }
}

impl CcUnitIncludes {
    /// The includes of a unit that read `inputs`, whose hashes are `contents`.
    pub(super) fn new(
        parsed: &CcArgs,
        path: CcSearchPath,
        inputs: &[PathBuf],
        contents: &[String],
        resolved: &CcReadSetProbes,
        name_maps: &[CcPrefixMap],
    ) -> Result<Self> {
        let cwd = parsed.invocation_env.cwd().context("cc invocation has no working directory")?;
        let mapped = |path: &str| cc_mapped_path(Path::new(path), name_maps);
        let label = |name: &str| if name.starts_with('/') { mapped(name) } else { name.to_string() };
        let plain = |path: &Path| cc_plain_path(&absolutize_path(cwd, path).to_string_lossy());
        let by_content: rustc_hash::FxHashMap<&str, &CcReadSetInput> =
            resolved.inputs.iter().map(|input| (input.content.as_str(), input)).collect();
        let mut read: Vec<(String, String)> = Vec::with_capacity(inputs.len());
        let mut names = Vec::new();
        let mut probes = Vec::new();
        let mut mapped_dirs: rustc_hash::FxHashMap<String, String> = Default::default();
        let mut once = rustc_hash::FxHashMap::default();
        for (input, content) in inputs.iter().zip(contents) {
            let input = plain(input);
            let (own, file) = input.rsplit_once('/').unwrap_or(("", &input));
            let own = own.to_string();
            let beside = mapped_dirs.entry(own.clone()).or_insert_with(|| mapped(&own)).clone();
            let name = |name: &str, quoted, places| CcSearchedName {
                beside: if quoted { beside.clone() } else { String::new() },
                label: label(name),
                name: name.to_string(),
                quoted,
                places,
                own: if quoted { vec![own.clone()] } else { Vec::new() },
            };
            let found = by_content.get(content.as_str());
            if let Some(found) = found {
                names.extend(found.includes.iter().map(|include| {
                    let places = if include.next { CcPlaces::ToLastRead } else { CcPlaces::ToFirstRead };
                    name(&include.name, include.quoted, places)
                }));
            }
            for probe in found.map(|found| &found.probes).into_iter().flatten().chain(&resolved.arguments) {
                probes.push(name(&probe.name.to_string_lossy(), probe.quoted, CcPlaces::Always));
            }
            read.push((input.clone(), format!("{}/{file}", beside.trim_end_matches('/'))));
            if resolved.all_once || found.is_some_and(|found| found.once) {
                once.insert(input, content.clone());
            }
        }
        // The preprocessor names them in the order of inclusion, and a record
        // in its own.
        read.sort_unstable_by(|(_, left), (_, right)| left.cmp(right));
        read.dedup();
        let by_path = read.iter().enumerate().map(|(index, (path, _))| (path.clone(), index)).collect();
        // Forced includes are looked for in the working directory first.
        let cwd_plain = plain(cwd);
        names.extend(cc_command_line_includes(&parsed.rest).into_iter().map(|name| CcSearchedName {
            beside: mapped(&cwd_plain),
            label: label(name),
            name: name.to_string(),
            quoted: true,
            places: CcPlaces::ToFirstRead,
            own: vec![cwd_plain.clone()],
        }));
        // GCC and Clang read this one before the source, where it exists.
        names.push(CcSearchedName {
            beside: String::new(),
            label: "stdc-predef.h".to_string(),
            name: "stdc-predef.h".to_string(),
            quoted: false,
            places: CcPlaces::ToFirstRead,
            own: Vec::new(),
        });
        let mut read_dirs = mapped_dirs.into_iter().map(|(dir, mapped)| (mapped, dir)).collect::<Vec<_>>();
        read_dirs.sort_unstable();
        let read_dirs = read_dirs.into_iter().map(|(_, dir)| dir).collect::<Vec<_>>();
        names.extend(resolved.defined.iter().map(|include| CcSearchedName {
            beside: "*".to_string(),
            label: label(&include.name),
            name: include.name.clone(),
            quoted: include.quoted,
            places: CcPlaces::All,
            own: if include.quoted { read_dirs.clone() } else { Vec::new() },
        }));
        names.sort_unstable();
        names.dedup();
        probes.sort_unstable();
        probes.dedup();
        let sources = parsed.sources.iter().map(|source| mapped(&plain(source))).collect::<Vec<_>>();
        let given = read.iter().map(|(_, path)| sources.contains(path)).collect();
        let by_mapped =
            read.iter().enumerate().map(|(index, (_, mapped))| (mapped.clone(), index)).collect();
        let mut by_file_name: rustc_hash::FxHashMap<String, Vec<usize>> = Default::default();
        for (index, (path, _)) in read.iter().enumerate() {
            let file = path.rsplit('/').next().unwrap_or(path);
            by_file_name.entry(file.to_string()).or_default().push(index);
        }
        Ok(Self {
            path,
            names,
            read,
            by_path,
            by_mapped,
            by_file_name,
            name_maps: name_maps.to_vec(),
            read_dirs,
            computed: resolved.computed,
            given,
            gnu: parsed.family == ToolFamily::Gnu,
            once,
            probes,
        })
    }

    /// Search for every include, in the directories as they are now.
    /// `compiled_from` is what the compile read, if that is not what the names
    /// come from.
    pub(super) fn search(
        &self,
        file_hasher: Option<&crate::cache_key::FileHasher<'_>>,
        compiled_from: Option<&HashSet<PathBuf>>,
    ) -> Result<CcIncludeSearch> {
        let mut listings = CcUnitListings::new(&self.path)?;
        // A compiler names a file by the way it came to it first, and another
        // include can come to it through another `..`.
        if self.read.iter().any(|(path, _)| path.contains("/..")) {
            for (index, (path, _)) in self.read.iter().enumerate() {
                let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
                let dir = listings.listed(dir)?;
                let first = *listings.read.entry((dir, file.to_string())).or_insert(index);
                if first != index {
                    listings.twins.push((first, index));
                }
            }
        }
        let mut hasher = blake3::Hasher::new();
        let mut passed_over = Vec::new();
        let compiled_from = compiled_from
            .map(|read| read.iter().map(|path| cc_plain_path(&path.to_string_lossy())).collect::<HashSet<_>>());
        self.search_names(&mut listings, &mut hasher, compiled_from.as_ref(), &mut passed_over)?;
        let one_file = self.fold_copies(&mut listings, &mut hasher);
        let availability = self.answers(&mut listings, file_hasher)?;
        let availability = match one_file {
            Some(names) => Some(format!("{} {names}", availability.unwrap_or_default())),
            None => availability,
        };
        hasher.update(availability.as_deref().unwrap_or_default().as_bytes());
        Ok(CcIncludeSearch {
            digest: hasher.finalize().to_hex().to_string(),
            stamps: listings.stamps(),
            behind: listings.behind,
            twins: listings.same,
            availability,
            passed_over,
        })
    }

    fn search_names(
        &self,
        listings: &mut CcUnitListings,
        hasher: &mut blake3::Hasher,
        compiled_from: Option<&HashSet<String>>,
        passed_over: &mut Vec<(String, String)>,
    ) -> Result<()> {
        let mut explained = self.given.clone();
        let mut found = Vec::with_capacity(self.names.len());
        for name in &self.names {
            let files = self.find(name, listings)?;
            for file in files.iter().filter_map(|found| found.file.as_ref()).filter(|file| file.how != CcRead::Twin) {
                if let Some(file) = file.read {
                    explained[file] = true;
                }
            }
            found.push((std::borrow::Cow::Borrowed(name), files));
        }
        for &(first, twin) in &listings.twins {
            let either = explained[first] || explained[twin];
            (explained[first], explained[twin]) = (either, either);
        }
        // The files that no name explains, and all of them when a directive
        // does not say its name: it can hide behind one that does.
        if self.computed || explained.contains(&false) {
            let dirs = self.dirs_by_real_path();
            for file in 0..self.read.len() {
                if self.given[file] || (explained[file] && !self.computed) {
                    continue;
                }
                for name in self.possible_names(&dirs, file) {
                    let files = self.find(&name, listings)?;
                    found.push((std::borrow::Cow::Owned(name), files));
                }
            }
        }
        // The read set comes in the order of inclusion or of a record.
        found.sort_by(|(left, _), (right, _)| left.cmp(right));
        found.dedup_by(|(left, _), (right, _)| left == right);
        for (name, files) in &found {
            let own = name.own.len();
            let mut read = files.iter().filter(|found| found.read().is_some()).map(|found| found.at);
            let last = match name.places {
                CcPlaces::ToFirstRead => files.iter().find(|found| listings.ends_with(own, found)).map(|found| found.at),
                _ => None,
            };
            let last = last.or_else(|| read.next_back());
            let last = last.or_else(|| (self.gnu && !self.once.is_empty()).then_some(usize::MAX));
            let last = match (name.places, last) {
                (CcPlaces::ToFirstRead | CcPlaces::ToLastRead, Some(last)) => last,
                (CcPlaces::All, Some(_)) | (CcPlaces::Always, _) => usize::MAX,
                (_, None) => continue,
            };
            fold_cc_memo_field(hasher, b"beside", name.beside.as_bytes());
            fold_cc_memo_field(hasher, if name.quoted { b"quoted" } else { b"angled" }, name.label.as_bytes());
            for place in files {
                // Any of the including file's directories may be the one that
                // counts, and a framework may stand further ahead than here.
                let anywhere = place.at < own || self.path.dirs[place.at - own].framework;
                if place.at > last && !anywhere {
                    continue;
                }
                hasher.update(&(place.at as u64).to_le_bytes());
                hasher.update(&[u8::from(place.gch)]);
                match &place.file {
                    None => {
                        hasher.update(b"-");
                    }
                    Some(CcCandidate { read: Some(_), how: CcRead::Named, .. }) => {
                        hasher.update(b"=");
                    }
                    Some(CcCandidate { read: Some(file), how, .. }) => {
                        let how: &[u8] = if *how == CcRead::Twin { b"twin" } else { b"linked" };
                        fold_cc_memo_field(hasher, how, self.read[*file].1.as_bytes());
                    }
                    Some(CcCandidate { path, read: None, dropped, .. }) => {
                        hasher.update(b"!");
                        if let Some(file) = dropped {
                            fold_cc_memo_field(hasher, b"dropped", self.read[*file].1.as_bytes());
                        }
                        if self.gnu && !self.once.is_empty() {
                            let state = cc_file_state(path).context("cannot stat GCC include candidate")?;
                            anyhow::ensure!(fs::metadata(path)?.is_file(), "GCC include candidate is not a file");
                            let content = fs::read(path)?;
                            anyhow::ensure!(cc_file_state(path).as_ref() == Some(&state), "GCC include candidate changed while reading");
                            fold_cc_memo_field(hasher, b"unread", blake3::hash(&content).as_bytes());
                            listings.same.push((PathBuf::from(path), state));
                        }
                    }
                }
                let Some(candidate) = &place.file else {
                    continue;
                };
                let compiled = candidate.how != CcRead::Twin
                    && match (candidate.read, compiled_from) {
                        (Some(file), Some(compiled_from)) => compiled_from.contains(&self.read[file].0),
                        (read, _) => read.is_some(),
                    };
                if !compiled {
                    passed_over.push((candidate.path.clone(), name.name.clone()));
                }
            }
        }
        Ok(())
    }

    /// Whether `name`, below any directory, can be a file that was read. The
    /// others were not taken in this unit, wherever they are, and half of the
    /// includes in a system's headers are such. GCC can name a file by where a
    /// link leads.
    fn can_be_read(&self, name: &str) -> bool {
        // Each include can come to a file through another `..`.
        let name = name.rsplit_once("../").map_or(name, |(_, name)| name);
        let file = name.rsplit('/').next().unwrap_or(name);
        let below = |path: &str| {
            path.strip_suffix(name).is_some_and(|dir| dir.is_empty() || dir.ends_with('/') || name.starts_with('/'))
        };
        self.gnu
            || self.by_file_name.get(file).is_some_and(|read| {
                read.iter().any(|&read| below(&self.read[read].0) || below(&self.read[read].1))
            })
    }

    /// Everywhere `name` stands in the search order.
    fn find(&self, name: &CcSearchedName, listings: &mut CcUnitListings) -> Result<Vec<CcFound>> {
        let mut found = Vec::new();
        let plain = cc_plain_path(&name.name);
        let header = CcHeaderFile::new(plain.rsplit('/').next().unwrap_or(&plain), self.gnu);
        if name.places != CcPlaces::Always && !self.can_be_read(&plain) {
            return Ok(found);
        }
        let sub = plain.rsplit_once('/').map_or("", |(sub, _)| sub);
        if plain.starts_with('/') {
            // Nothing else in the directory matters, and it can be one that
            // can't vouch for its listing: a macro may name a file in `/sys`.
            let dir = listings.listed_for_a_name(sub)?;
            self.find_in(0, dir, &header, listings, &mut found)?;
            for path in [Some(plain.to_string()), header.gch.as_ref().map(|gch| format!("{sub}/{gch}"))].into_iter().flatten() {
                let behind = cc_behind(&path);
                listings.behind.push((path, behind));
            }
            return Ok(found);
        }
        // Beside the including file, as nearly every quoted name is. Nothing
        // comes before it, and a record is used only while the file is there,
        // so the directory need not be looked at. (A new `.gch` is in the key,
        // see `cc_implicit_pch_key`.)
        if let (CcPlaces::ToFirstRead, [own]) = (name.places, name.own.as_slice()) {
            let path = format!("{}/{plain}", own.trim_end_matches('/'));
            if let Some(&read) = self.by_path.get(&path) {
                found.push(CcFound {
                    at: 0,
                    gch: false,
                    file: Some(CcCandidate { path, read: Some(read), how: CcRead::Named, dropped: None }),
                });
                return Ok(found);
            }
        }
        let sub = listings.sub(sub);
        for (at, dir) in name.own.iter().enumerate() {
            let dir = listings.listed(dir)?;
            if let Some(dir) = listings.below(dir, sub)? {
                self.find_in(at, dir, &header, listings, &mut found)?;
            }
        }
        // What comes behind the file that a plain include takes does not
        // count, except in frameworks: `-F` stands between the `-I`s to Clang.
        let taken = |found: &[CcFound], listings: &CcUnitListings| {
            name.places == CcPlaces::ToFirstRead
                && found.iter().any(|found| listings.ends_with(name.own.len(), found))
        };
        // `#include_next <name>` in a file from one of the `-iquote`
        // directories goes on with the next of them, and so does its probe.
        let angled = !name.quoted && name.places == CcPlaces::ToFirstRead;
        let first = if angled { self.path.angled } else { 0 };
        for (at, searched) in self.path.dirs.iter().enumerate().skip(first) {
            let dir = listings.searched[at];
            let at = name.own.len() + at;
            if !searched.framework {
                if taken(&found, listings) {
                    continue;
                }
                if let Some(dir) = listings.below(dir, sub)? {
                    self.find_in(at, dir, &header, listings, &mut found)?;
                }
            } else if let Some((framework, rest)) = plain.split_once('/') {
                let below = rest.rsplit_once('/').map_or(String::new(), |(below, _)| format!("/{below}"));
                for headers in ["Headers", "PrivateHeaders"] {
                    let sub = listings.sub(&format!("{framework}.framework/{headers}{below}"));
                    if let Some(dir) = listings.below(dir, sub)? {
                        self.find_in(at, dir, &header, listings, &mut found)?;
                    }
                }
            }
        }
        Ok(found)
    }

    fn find_in(
        &self,
        at: usize,
        dir: usize,
        header: &CcHeaderFile<'_>,
        listings: &mut CcUnitListings,
        found: &mut Vec<CcFound>,
    ) -> Result<()> {
        let (place, file) = (dir, header.name);
        let listed = &mut listings.dirs[dir];
        let Some(listing) = &listed.found.listing else {
            return Ok(());
        };
        let dir = listed.path.trim_end_matches('/');
        let has = |file: &str| listing.provides(Path::new(dir), OsStr::new(file));
        let gch = header.gch.as_deref().map(has).transpose()?.unwrap_or(false);
        let mut candidate = None;
        if has(file)? {
            let path = format!("{dir}/{file}");
            let read = self.by_path.get(&path).or_else(|| listings.read.get(&(place, file.to_string()))).copied().or_else(|| {
                // Once for a directory: this is the spelling of every header
                // in a build that names its directories through `..`.
                let mapped = listed.mapped.get_or_insert_with(|| cc_mapped_path(Path::new(dir), &self.name_maps));
                self.by_mapped.get(&format!("{}/{file}", mapped.trim_end_matches('/'))).copied()
            });
            if read.is_some() {
                candidate = Some(CcCandidate { path, read, how: CcRead::Named, dropped: None });
            } else {
                let behind = cc_behind(&path);
                listings.behind.push((path.clone(), behind));
                // A directory, or a link to nothing, is passed by.
                if matches!(behind, Some((_, _, false))) {
                    // The name of another place for a file that was read. GCC
                    // names a system header by its real path when that is
                    // shorter, and Clang never does.
                    let real = fs::canonicalize(&path).ok().and_then(|real| self.read_as(&real.to_string_lossy()));
                    let read = real.filter(|_| self.gnu).map(|read| (read, CcRead::Linked));
                    candidate = Some(match read.or_else(|| self.twin(&path, listings)) {
                        Some((read, how)) => CcCandidate { path, read: Some(read), how, dropped: None },
                        None => CcCandidate { path, read: None, how: CcRead::Named, dropped: real },
                    });
                }
            }
        }
        if gch || candidate.is_some() {
            found.push(CcFound { at, gch, file: candidate });
        }
        Ok(())
    }

    /// Which files that were read the compiler would now take for one another,
    /// and read only the first of. A checkout can give equal files one time,
    /// which is enough for GCC, and then it does not list the second. A link
    /// can make two names lead to one file: Clang lists both, so their digest
    /// is returned for the key.
    fn fold_copies(&self, listings: &mut CcUnitListings, hasher: &mut blake3::Hasher) -> Option<String> {
        let mut first: rustc_hash::FxHashMap<&str, &(String, String)> = Default::default();
        let mut copies: BTreeMap<&str, Vec<&(String, String)>> = BTreeMap::new();
        for file in &self.read {
            if let Some(content) = self.once.get(&file.0)
                && let Some(first) = first.insert(content, file)
            {
                copies.entry(content).or_insert_with(|| vec![first]).push(file);
            }
        }
        let mut by_place: BTreeMap<_, Vec<&str>> = BTreeMap::new();
        let mut by_time: BTreeMap<_, Vec<&str>> = BTreeMap::new();
        for (content, files) in copies {
            for (path, mapped) in files {
                if let Some(state) = cc_file_state(path) {
                    by_place.entry((state.device, state.inode)).or_default().push(mapped);
                    if self.gnu {
                        by_time.entry((content, cc_seen_by_gcc(&state))).or_default().push(mapped);
                    }
                    listings.same.push((PathBuf::from(path), state));
                }
            }
        }
        // By their names: inodes and times say nothing about the unit.
        let digest = |same: Vec<Vec<&str>>| {
            let mut same = same.into_iter().filter(|same| same.len() > 1).collect::<Vec<_>>();
            same.sort_unstable();
            let mut hasher = blake3::Hasher::new();
            for files in &same {
                fold_cc_memo_field(&mut hasher, b"same", files.join("\0").as_bytes());
            }
            (!same.is_empty()).then(|| hasher.finalize().to_hex().to_string())
        };
        if let Some(same) = digest(by_time.into_values().collect()) {
            fold_cc_memo_field(hasher, b"by-time", same.as_bytes());
        }
        digest(by_place.into_values().collect())
    }

    /// The file that was read in place of `path`.
    fn twin(&self, path: &str, listings: &mut CcUnitListings) -> Option<(usize, CcRead)> {
        if !self.gnu || self.once.is_empty() {
            return None;
        }
        let read = listings.by_size.get_or_insert_with(|| {
            let mut by_size: rustc_hash::FxHashMap<_, Vec<usize>> = Default::default();
            for (index, (path, _)) in self.read.iter().enumerate().filter(|(_, (path, _))| self.once.contains_key(path)) {
                if let Some(state) = cc_file_state(path) {
                    by_size.entry(cc_seen_by_gcc(&state)).or_default().push(index);
                }
            }
            by_size
        });
        let twin = cc_file_state(path)?;
        let read = read.get(&cc_seen_by_gcc(&twin))?;
        let content = blake3::hash(&fs::read(path).ok()?).to_hex();
        let read = *read.iter().find(|&&read| self.once.get(&self.read[read].0).is_some_and(|read| **read == *content))?;
        let first = &self.read[read].0;
        listings.same.push((PathBuf::from(first), cc_file_state(first)?));
        listings.same.push((PathBuf::from(path), twin));
        Some((read, CcRead::Twin))
    }

    /// Which of the files read `path` names.
    fn read_as(&self, path: &str) -> Option<usize> {
        let found = self.by_path.get(path);
        found.or_else(|| self.by_mapped.get(&cc_mapped_path(Path::new(path), &self.name_maps))).copied()
    }

    /// Every directory that a name can be relative to, as spelled, by its real
    /// path and as the key names it.
    fn dirs_by_real_path(&self) -> Vec<(String, bool)> {
        let mut dirs = Vec::new();
        for dir in &self.path.dirs {
            dirs.push((dir.path.clone(), dir.framework));
            if let Ok(real) = fs::canonicalize(&dir.path) {
                dirs.push((real.to_string_lossy().into_owned(), dir.framework));
            }
        }
        dirs.extend(self.read_dirs.iter().map(|dir| (dir.clone(), false)));
        let mapped = dirs
            .iter()
            .map(|(dir, framework)| (cc_mapped_path(Path::new(dir), &self.name_maps), *framework))
            .collect::<Vec<_>>();
        dirs.extend(mapped);
        dirs.sort_unstable();
        dirs.dedup();
        dirs
    }

    /// The names that an include directive which does not say could give a file
    /// that was read: its path below any of `dirs`.
    fn possible_names(&self, dirs: &[(String, bool)], file: usize) -> Vec<CcSearchedName> {
        let (read, mapped) = &self.read[file];
        let mut names = BTreeMap::new();
        for (dir, framework) in dirs {
            let below = |read: &'_ str| -> Option<String> {
                Some(read.strip_prefix(dir.trim_end_matches('/'))?.strip_prefix('/')?.to_string())
            };
            // A root spelled through `..` is no part of the name. Mapped it is
            // gone, and the name is found there.
            let spelled = |below: &String| read == mapped || !below.split('/').any(|part| part == "..");
            let Some(below) = below(mapped).or_else(|| below(read).filter(spelled)) else {
                continue;
            };
            if !framework {
                names.insert(below, CcPlaces::All);
            } else if let Some((outer, header)) = below.rsplit_once(".framework/")
                && let Some((_, header)) = header.split_once("Headers/")
            {
                let framework = outer.rsplit('/').next().unwrap_or(outer);
                // A framework inside another is searched for after everything
                // else, from the file that includes it.
                let inner = outer.contains(".framework/");
                names.insert(format!("{framework}/{header}"), if inner { CcPlaces::Always } else { CcPlaces::All });
            }
        }
        names
            .into_iter()
            .map(|(name, places)| CcSearchedName {
                beside: "*".to_string(),
                label: name.clone(),
                name,
                quoted: true,
                places,
                own: self.read_dirs.clone(),
            })
            .collect()
    }

    /// Digest of what each `__has_include` finds.
    ///
    /// Every place counts, not only the first: `__has_include_next` may depend
    /// on a later one. Quoted probes also look beside the header that asks,
    /// even when it lies outside all include directories.
    fn answers(
        &self,
        listings: &mut CcUnitListings,
        file_hasher: Option<&crate::cache_key::FileHasher<'_>>,
    ) -> Result<Option<String>> {
        if self.probes.is_empty() {
            return Ok(None);
        }
        let mut known = rustc_hash::FxHashMap::default();
        let mut hasher = blake3::Hasher::new();
        for probe in &self.probes {
            fold_cc_memo_field(&mut hasher, b"beside", probe.beside.as_bytes());
            fold_cc_memo_field(&mut hasher, b"name", probe.label.as_bytes());
            for place in self.find(probe, listings)? {
                let Some(CcCandidate { path, .. }) = place.file else {
                    continue;
                };
                let available = match known.get(&path) {
                    Some(available) => *available,
                    None => {
                        let available = cc_header_probe_available(Path::new(&path), file_hasher)?;
                        known.insert(path, available);
                        available
                    }
                };
                if available {
                    hasher.update(&(place.at as u64).to_le_bytes());
                }
            }
        }
        Ok(Some(hasher.finalize().to_hex().to_string()))
    }
}

#[cfg(test)]
impl CcUnitIncludes {
    pub(super) fn probe_names(&self) -> Vec<&str> {
        self.probes.iter().map(|probe| probe.name.as_str()).collect()
    }
}

/// The operands of `-include`, `--include` and `-imacros`, in any spelling.
fn cc_command_line_includes(rest: &[String]) -> Vec<&str> {
    let mut names = Vec::new();
    let mut index = 0;
    while let Some(arg) = rest.get(index).filter(|arg| *arg != "--") {
        if ["-include", "--include", "-imacros", "--imacros"].contains(&arg.as_str()) {
            names.extend(rest.get(index + 1).map(String::as_str));
        } else {
            names.extend(arg.strip_prefix("--include=").or_else(|| arg.strip_prefix("--imacros=")));
        }
        index += if takes_separate_value(rest, index) { 2 } else { 1 };
    }
    names
}

struct CcListedDir {
    path: String,
    /// As the key names it, once that was needed.
    mapped: Option<String>,
    found: CcStampedListing,
    /// The listing of the directory above says that this one is not there.
    implied: bool,
    /// Listed for absolute names alone, each of which is looked at by itself.
    for_names: bool,
}

/// The directories one search looks into, each listed once.
struct CcUnitListings {
    dirs: Vec<CcListedDir>,
    by_path: rustc_hash::FxHashMap<String, usize>,
    /// The [`CcSearchPath`], by position.
    searched: Vec<usize>,
    /// Which of them are system directories too, further back. The compiler
    /// drops the place in front, but not for `-iquote` in Clang, and not when
    /// a variable of another language names the system directory. So the
    /// places up to the one further back count as well.
    repeated: Vec<bool>,
    /// The directory parts of names.
    subs: rustc_hash::FxHashMap<String, usize>,
    sub_names: Vec<String>,
    /// By directory and directory part. `None` for one that is not there.
    below: rustc_hash::FxHashMap<(usize, usize), Option<usize>>,
    /// The files that were read, by directory and name.
    read: rustc_hash::FxHashMap<(usize, String), usize>,
    /// One file read under two names: the first and another.
    twins: Vec<(usize, usize)>,
    /// The working directory. The way up from it is taken as spelled: a build
    /// directory and those above it change all the time.
    cwd: String,
    /// See [`CcIncludeSearch::behind`].
    behind: Vec<(String, CcBehind)>,
    /// See [`CcIncludeSearch::twins`].
    same: Vec<(PathBuf, CcDirectoryState)>,
    /// The files that were read by size and time, once that was needed.
    by_size: Option<rustc_hash::FxHashMap<(u64, i64), Vec<usize>>>,
}

impl CcUnitListings {
    fn new(path: &CcSearchPath) -> Result<Self> {
        let mut listings = Self {
            dirs: Vec::new(),
            by_path: Default::default(),
            searched: Vec::with_capacity(path.dirs.len()),
            repeated: Vec::new(),
            subs: Default::default(),
            sub_names: Vec::new(),
            below: Default::default(),
            read: Default::default(),
            twins: Vec::new(),
            cwd: path.cwd.clone(),
            behind: Vec::new(),
            same: Vec::new(),
            by_size: None,
        };
        listings.sub("");
        for dir in &path.dirs {
            let id = listings.listed(&dir.path)?;
            listings.searched.push(id);
        }
        let places = listings.searched.iter().map(|&id| {
            let dir = &listings.dirs[id];
            dir.found.listing.as_ref().and_then(|_| cc_behind(&dir.path))
        });
        // Without a user directory nothing can be named twice.
        let places = if path.system == 0 { Vec::new() } else { places.collect::<Vec<_>>() };
        let (user, system) = places.split_at(path.system.min(places.len()));
        let system = system.iter().flatten().collect::<HashSet<_>>();
        listings.repeated = user.iter().map(|place| place.as_ref().is_some_and(|place| system.contains(place))).collect();
        Ok(listings)
    }

    /// Whether a plain include surely takes `found` or something before it.
    /// `own` is how many directories of including files come first. No twin is
    /// sure: nothing says that the compiler came to it.
    fn ends_with(&self, own: usize, found: &CcFound) -> bool {
        let repeated = found.at.checked_sub(own).and_then(|at| self.repeated.get(at));
        found.file.as_ref().is_some_and(|file| file.read.is_some() && file.how != CcRead::Twin)
            && !repeated.copied().unwrap_or(false)
    }

    fn listed(&mut self, path: &str) -> Result<usize> {
        let id = self.list(path)?;
        self.dirs[id].for_names = false;
        Ok(id)
    }

    fn listed_for_a_name(&mut self, path: &str) -> Result<usize> {
        let known = self.dirs.len();
        let id = self.list(path)?;
        if id >= known {
            self.dirs[id].for_names = true;
        }
        Ok(id)
    }

    fn list(&mut self, path: &str) -> Result<usize> {
        let path = if path.is_empty() { "/" } else { path };
        if let Some(&id) = self.by_path.get(path) {
            return Ok(id);
        }
        if let Some(short) = self.shortened(path)? {
            let id = self.listed(&short)?;
            self.by_path.insert(path.to_string(), id);
            return Ok(id);
        }
        let above = path
            .rsplit_once('/')
            .map(|(above, name)| (if above.is_empty() { "/" } else { above }, name))
            .and_then(|(above, name)| Some((self.by_path.get(above)?, name)));
        let implied = match above.map(|(&above, name)| (&self.dirs[above], name)) {
            Some((above, name)) if name != ".." && !above.for_names => match &above.found.listing {
                Some(listing) => !listing.provides(Path::new(&above.path), OsStr::new(name))?,
                None => true,
            },
            _ => false,
        };
        let found = if implied {
            CcStampedListing { listing: None, stamp: None }
        } else {
            CcStampedListing::read(Path::new(path))?
        };
        self.dirs.push(CcListedDir { path: path.to_string(), mapped: None, found, implied, for_names: false });
        self.by_path.insert(path.to_string(), self.dirs.len() - 1);
        Ok(self.dirs.len() - 1)
    }

    /// `path` without each `name/..` whose name is a directory and no link, or
    /// `None` when there is none. Units name a few directories in very many
    /// ways (`crypto/x509/../asn1/..`).
    fn shortened(&mut self, path: &str) -> Result<Option<String>> {
        if !path.contains("/..") {
            return Ok(None);
        }
        let mut root = path
            .strip_prefix(self.cwd.as_str())
            .filter(|rest| rest.starts_with('/'))
            .map_or(0, |_| self.cwd.len());
        while root > 0 && (path[root..].starts_with("/../") || &path[root..] == "/..") {
            root += "/..".len();
        }
        let mut short = path[..root].to_string();
        for name in path[root..].split('/').filter(|name| !name.is_empty()) {
            if name == ".." && short.len() > root {
                let (above, last) = short.rsplit_once('/').unwrap_or(("", &short));
                let (above, last) = (above.to_string(), last.to_string());
                let id = self.listed(&above)?;
                let listing = self.dirs[id].found.listing.as_ref();
                if !listing.is_some_and(|listing| listing.directories.contains(OsStr::new(&last))) {
                    return Ok(None);
                }
                short = above;
            } else {
                short.push('/');
                short.push_str(name);
            }
        }
        Ok((short != path).then_some(short))
    }

    fn sub(&mut self, sub: &str) -> usize {
        if let Some(&id) = self.subs.get(sub) {
            return id;
        }
        self.sub_names.push(sub.to_string());
        self.subs.insert(sub.to_string(), self.sub_names.len() - 1);
        self.sub_names.len() - 1
    }

    /// `sub` in `dir`, or `None` when there is nothing of that name.
    fn below(&mut self, dir: usize, sub: usize) -> Result<Option<usize>> {
        // The empty one, which `new` puts first.
        if sub == 0 {
            return Ok(Some(dir));
        }
        if let Some(&below) = self.below.get(&(dir, sub)) {
            return Ok(below);
        }
        let name = &self.sub_names[sub];
        // Most directories lack most subdirectories, and their own listing
        // says so.
        let first = name.split('/').next().unwrap_or_default();
        let CcListedDir { path, found, .. } = &self.dirs[dir];
        let there = match &found.listing {
            None => false,
            Some(_) if first == ".." => true,
            Some(listing) => listing.provides(Path::new(path), OsStr::new(first))?,
        };
        let path = format!("{}/{name}", path.trim_end_matches('/'));
        let below = if there { Some(self.listed(&path)?) } else { None };
        self.below.insert((dir, sub), below);
        Ok(below)
    }

    /// Every directory with its stamp; `None` when any of them has none, or
    /// when a twin was written too recently for its times to vouch for it.
    fn stamps(&self) -> Option<CcListingStamps> {
        let now = CcClock::now()?;
        if !self.same.iter().all(|(_, state)| cc_listing_settled(state.ctime_ns, now.wall_ns)) {
            return None;
        }
        self.dirs
            .iter()
            .filter(|dir| !dir.implied && !dir.for_names)
            .map(|dir| Some((PathBuf::from(&dir.path), dir.found.stamp.clone()?)))
            .collect()
    }
}

#[cfg(test)]
mod gcc_copy_tests {
    use super::*;

    fn omitted_header_edit_changes_digest(probe: bool) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("a")).unwrap();
        fs::create_dir(root.join("b")).unwrap();
        let first = root.join("a/x.h");
        let second = root.join("b/x.h");
        let source = root.join("unit.c");
        fs::write(&first, b"#pragma once\n#define VALUE 7\n").unwrap();
        let second_text: &[u8] = if probe { b"#pragma once\n#define VALUE 7\n" } else { b"\xef\xbb\xbf#pragma once\n#define VALUE 7\n" };
        fs::write(&second, second_text).unwrap();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        for path in [&first, &second] {
            fs::File::open(path).unwrap().set_times(fs::FileTimes::new().set_modified(old)).unwrap();
        }
        let text = if probe {
            "#if __has_include(\"a/x.h\")\n#endif\n#import \"b/x.h\"\n#ifndef VALUE\n#define VALUE 0\n#endif\nint value = VALUE;\n"
        } else {
            "#include \"a/x.h\"\n#include \"b/x.h\"\nint value = VALUE;\n"
        };
        fs::write(&source, text).unwrap();
        let args = vec!["gcc".to_string(), "-c".to_string(), source.to_string_lossy().into_owned()];
        let parsed = CcArgs::parse(&args).unwrap();
        let inputs = if probe { vec![source.clone()] } else { vec![source.clone(), first.clone()] };
        let before = digest_cc_include_shadowing(&parsed, &inputs).unwrap();
        assert_eq!(before, digest_cc_include_shadowing(&parsed, &inputs).unwrap());
        fs::write(root.join("unrelated.h"), b"#define OTHER 1\n").unwrap();
        assert_eq!(before, digest_cc_include_shadowing(&parsed, &inputs).unwrap());
        fs::write(&second, b"#define VALUE 13\n").unwrap();
        assert_ne!(before, digest_cc_include_shadowing(&parsed, &inputs).unwrap(), "probe={probe}");
    }

    #[test]
    fn bom_copy_edit_changes_the_digest() {
        omitted_header_edit_changes_digest(false);
    }

    #[test]
    fn probed_copy_edit_changes_the_digest() {
        omitted_header_edit_changes_digest(true);
    }
}
