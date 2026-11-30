use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use crate::target_gc::collect::Why;
use crate::target_gc::layout::{ArtifactId, DiskArtifact, Layout, UnitId};
use crate::target_gc::state::Trash;

#[derive(Debug, Clone)]
pub(crate) struct Managed {
    pub artifact: DiskArtifact,
    pub serves: Option<UnitId>,
}

pub(crate) fn scan(profile: &Path) -> io::Result<Vec<Managed>> {
    let dirs = crate::incremental_policy::managed_dirs(profile)?;
    Ok(dirs
        .into_iter()
        .map(|dir| Managed {
            serves: dir.fingerprint.as_deref().and_then(unit_of_fingerprint_dir),
            artifact: DiskArtifact { id: ArtifactId::KacheAuto(dir.name), paths: vec![dir.path], modified: dir.modified },
        })
        .collect())
}

pub(crate) fn unit_of_fingerprint_dir(relative: &str) -> Option<UnitId> {
    let (key, layout) = match relative.strip_suffix("/fingerprint") {
        Some(unit_dir) => (unit_dir, Layout::PerUnit),
        None => (relative, Layout::Legacy),
    };
    match ArtifactId::from_key(key)? {
        ArtifactId::Unit(unit) if unit.layout == layout => Some(unit),
        _ => None,
    }
}

pub(crate) fn follow_units(serves: &BTreeMap<ArtifactId, UnitId>, planned: &[(ArtifactId, Why)], disk: &BTreeMap<ArtifactId, DiskArtifact>) -> Vec<(ArtifactId, Why)> {
    let removed: BTreeMap<&UnitId, Why> = planned
        .iter()
        .filter_map(|(artifact, why)| match artifact {
            ArtifactId::Unit(unit) => Some((unit, *why)),
            _ => None,
        })
        .collect();
    serves
        .iter()
        .filter_map(|(state, unit)| {
            let why = match removed.get(unit) {
                Some(why) => *why,
                None if !disk.contains_key(&ArtifactId::Unit(unit.clone())) => Why::UnitGone,
                None => return None,
            };
            Some((state.clone(), why))
        })
        .collect()
}

pub(crate) fn retire(dir: &Path, trash: &Trash) -> io::Result<()> {
    crate::incremental_policy::retire(dir, |dir| trash.take(dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target_gc::collect::LastUsed;
    use crate::target_gc::layout::UnitHash;

    const HASH: &str = "79e076832f50e6da";

    fn unit(layout: Layout, package: &str) -> UnitId {
        UnitId { layout, package: package.into(), hash: UnitHash::parse(HASH).unwrap() }
    }

    fn state(n: u8) -> ArtifactId {
        ArtifactId::KacheAuto(format!("v3/{}", format!("{n:02x}").repeat(32)))
    }

    #[test]
    fn a_marker_names_a_unit_in_either_layout_and_nothing_else() {
        assert_eq!(unit_of_fingerprint_dir(&format!("build/dep/{HASH}/fingerprint")), Some(unit(Layout::PerUnit, "dep")));
        assert_eq!(unit_of_fingerprint_dir(&format!(".fingerprint/my-dep-{HASH}")), Some(unit(Layout::Legacy, "my-dep")));
        for other in [format!("build/dep/{HASH}"), format!(".fingerprint/dep-{HASH}/fingerprint"), format!("build/../{HASH}/fingerprint"), format!("/build/dep/{HASH}/fingerprint"), "build/dep/79E076832F50E6DA/fingerprint".to_owned(), format!("deps/dep-{HASH}"), String::new()] {
            assert_eq!(unit_of_fingerprint_dir(&other), None, "{other}");
        }
    }

    #[test]
    fn state_goes_with_its_unit_or_after_it_and_stays_with_a_kept_one() {
        let (kept, aged, outdated, gone) = (unit(Layout::PerUnit, "kept"), unit(Layout::PerUnit, "aged"), unit(Layout::Legacy, "outdated"), unit(Layout::PerUnit, "gone"));
        let disk: BTreeMap<ArtifactId, DiskArtifact> = [&kept, &aged, &outdated].into_iter().map(|unit| {
            let id = ArtifactId::Unit(unit.clone());
            (id.clone(), DiskArtifact { id, paths: Vec::new(), modified: None })
        }).collect();
        let serves = BTreeMap::from([(state(1), kept.clone()), (state(2), aged.clone()), (state(3), outdated.clone()), (state(4), gone.clone()), (state(5), aged.clone())]);
        let why = Why::Aged(LastUsed::GenerationsAgo(2));
        let planned = [(ArtifactId::Unit(aged), why), (ArtifactId::Unit(outdated), Why::Outdated), (state(9), why)];
        let followed: BTreeMap<ArtifactId, Why> = follow_units(&serves, &planned, &disk).into_iter().collect();
        assert_eq!(followed, BTreeMap::from([(state(2), why), (state(3), Why::Outdated), (state(4), Why::UnitGone), (state(5), why)]));
    }
}
