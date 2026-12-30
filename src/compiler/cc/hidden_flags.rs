//! Flags the compiler takes from somewhere else than its command line: a Clang
//! configuration file, `CCC_OVERRIDE_OPTIONS` or a GCC specs file.
//!
//! Their text is in the key, which is enough for a flag that only changes the
//! code. Some flags need more: another output to restore, a file to hash, a
//! path the object holds. Those checks read the command line, so a hidden flag
//! that needs one leaves the unit out of the cache.

use super::*;

/// Fail when a hidden flag needs a check of its own.
pub(super) fn cc_check_hidden_flags(parsed: &CcArgs, resolved: &crate::probe::ResolvedConfig) -> Result<()> {
    for file in resolved.config_inputs.iter().flat_map(|inputs| inputs.files()) {
        let flags = crate::probe::config_file_flags(Path::new(file))
            .with_context(|| format!("cc: reading configuration file {file}"))?;
        cc_check_flags(parsed, &flags, file)?;
    }
    let variable = "CCC_OVERRIDE_OPTIONS";
    if parsed.family != ToolFamily::Gnu
        && let Some(edits) = parsed.invocation_env.var_os(variable)
    {
        let edits = edits.to_str().context("cc: CCC_OVERRIDE_OPTIONS is not UTF-8")?;
        let mut flags = Vec::new();
        for edit in edits.trim_start_matches('#').split(' ').filter(|edit| !edit.is_empty()) {
            // The other edits take flags away or rewrite them, and then the
            // command line says more than the compiler does.
            let flag = edit
                .strip_prefix(['^', '+'])
                .or_else(|| edit.starts_with('O').then_some("-O"))
                .with_context(|| format!("cc: {variable} edits the command line"))?;
            flags.push(flag.to_string());
        }
        cc_check_flags(parsed, &flags, variable)?;
    }
    // The language of a specs file is not parsed. What it adds is in the
    // command of the compiler proper.
    if let Some(specs) = parsed.rest.iter().find(|arg| arg.starts_with("-specs=")) {
        for flag in resolved.resolved_tokens.iter().flatten().filter(|flag| !parsed.rest.contains(flag)) {
            anyhow::ensure!(!cc_flag_has_own_check(flag), "cc: {specs} adds {flag}");
        }
    }
    Ok(())
}

fn cc_check_flags(parsed: &CcArgs, flags: &[String], source: &str) -> Result<()> {
    let mut index = 0;
    while let Some(flag) = flags.get(index) {
        // Clang takes a flag marked so for linking alone.
        let linking = flag.starts_with('$');
        let refused = !linking
            && flag.starts_with('-')
            && !parsed.rest.contains(flag)
            && (cc_flag_has_own_check(flag)
                || match classify_cc_flag(flag) {
                    Some(FlagClass::ParserHandled) => true,
                    Some(FlagClass::NoObjectEffect) => flag.starts_with("-M") || flag.starts_with("-o"),
                    Some(_) => false,
                    None => !CC_TOOLCHAIN_FLAGS.iter().any(|known| flag.starts_with(known)),
                });
        anyhow::ensure!(!refused, "cc: {source} adds {flag}");
        index += if takes_separate_value(flags, index) || CC_FLAGS_WITH_WORD.contains(&flag.as_str()) { 2 } else { 1 };
    }
    Ok(())
}

/// Whether something in this module acts on the flag beyond keying it.
fn cc_flag_has_own_check(flag: &str) -> bool {
    cc_report_flag(flag)
        || ["--coverage", "-gsplit-dwarf", "-frecord-gcc-switches", "-emit-llvm"].contains(&flag)
        || ["-fprofile-", "-ftest-coverage", "-fdump-", "-save-temps", "-fplugin"]
            .iter()
            .any(|prefix| flag.starts_with(prefix))
}

/// Flags for linking or finding the toolchain, which a compile ignores or
/// which show in the directories that the compiler lists. Configuration files
/// are made for them, and no command that is cached has them.
const CC_TOOLCHAIN_FLAGS: &[&str] = &[
    "-Wl,", "-Xlinker", "-L", "-l", "-B", "-rtlib=", "--rtlib=", "-unwindlib=", "--unwindlib=", "--ld-path=",
    "--gcc-toolchain=", "--gcc-install-dir=", "-resource-dir=", "-static", "-shared", "-pie", "-no-pie", "-rpath",
    "-cxx-isystem", "-stdlib++-isystem", "--target", "-F", "-iframework", "--sysroot",
];

/// Of those, the ones whose value is the next word.
const CC_FLAGS_WITH_WORD: &[&str] =
    &["-Xlinker", "-L", "-l", "-B", "-rpath", "-cxx-isystem", "-stdlib++-isystem", "-F", "-iframework", "--sysroot"];
