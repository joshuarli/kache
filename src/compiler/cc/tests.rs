use super::*;

fn wp_args_for_family(args: &[&str], family: Option<crate::probe::ProbedFamily>) -> CcArgs {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", OsStr::new(""))],
        Some(dir.path().to_owned()),
        None,
        dir.path().to_owned(),
    );
    let mut parsed = CcArgs::parse_for(&s(args), &env).unwrap();
    parsed.probed_family = family;
    if parsed.depinfo.is_none() {
        parsed.depinfo = cc_wp_dependency_spec(&parsed);
    }
    parsed
}

#[test]
fn wp_depfiles_use_the_existing_depinfo_model() {
    for program in ["gcc", "clang"] {
        for (flag, system) in [("-Wp,-MD,deps.tmp", true), ("-Wp,-MMD,deps.tmp", false)] {
            let family = if program == "gcc" {
                crate::probe::ProbedFamily::Gnu
            } else {
                crate::probe::ProbedFamily::Clang
            };
            let parsed = wp_args_for_family(
                &[program, flag, "-c", "src/unit.c", "-o", "out.o"],
                Some(family),
            );
            assert!(parsed.refuse_reasons(&[]).is_empty());
            assert_eq!(
                parsed.depinfo_output_path(),
                Some(PathBuf::from("deps.tmp"))
            );
            assert_eq!(parsed.depinfo.as_ref().unwrap().include_system, system);
            assert_eq!(
                parsed.depinfo.as_ref().unwrap().targets,
                if program == "gcc" {
                    vec![("unit.o".into(), false)]
                } else {
                    vec![]
                }
            );
            assert_eq!(cc_direct_key_shape_ok(&parsed), system);
            assert_eq!(build_preprocess_args(&parsed), s(&["-E", "src/unit.c"]));
            assert!(
                !parsed
                    .probe_args()
                    .iter()
                    .any(|arg| arg.starts_with("-Wp,"))
            );
            assert!(
                parsed
                    .compiler_output_paths()
                    .contains(&PathBuf::from("deps.tmp"))
            );
            assert_eq!(
                cc_depinfo_object_target(&parsed),
                if program == "gcc" {
                    None
                } else {
                    Some("out.o".into())
                }
            );
        }
    }
    for flag in ["-Wp,-MD", "-Wp,-MMD"] {
        let parsed = wp_args_for_family(
            &["clang", flag, "-c", "unit.c", "-o", "out.o"],
            Some(crate::probe::ProbedFamily::Clang),
        );
        assert!(parsed.refuse_reasons(&[]).is_empty());
        assert_eq!(parsed.depinfo_output_path(), Some(PathBuf::from("out.d")));
    }
}

#[test]
fn wp_depfiles_refuse_unsafe_or_ambiguous_forms() {
    for program in ["gcc", "clang"] {
        for flag in [
            "-Wp,-MMD,",
            "-Wp,-MD,",
            "-Wp,-MMD,-",
            "-Wp,-MMD,u.d,-MT,u.o",
            "-Wp,-MMD,u.d,-DVALUE=1",
            "-Wp,-DVALUE=1,-MD",
            "-Wp,-DVALUE=a,b",
            "-Wp,-D",
        ] {
            let parsed = wp_args_for_family(
                &[program, flag, "-c", "unit.c", "-o", "out.o"],
                Some(crate::probe::ProbedFamily::Gnu),
            );
            assert!(!parsed.refuse_reasons(&[]).is_empty(), "{program} {flag}");
        }
        for other in [
            "-MD",
            "-MMD",
            "-MP",
            "-MG",
            "-MF",
            "-MT",
            "-MQ",
            "-Xclang",
            "-Xpreprocessor",
            "-Wp,-MD,other.d",
        ] {
            let parsed = wp_args_for_family(
                &[
                    program,
                    "-Wp,-MMD,u.d",
                    other,
                    "other",
                    "-c",
                    "unit.c",
                    "-o",
                    "out.o",
                ],
                Some(crate::probe::ProbedFamily::Gnu),
            );
            assert!(!parsed.refuse_reasons(&[]).is_empty(), "{program} {other}");
        }
    }
    for program in ["gcc", "cc", "c++", "clang-cl"] {
        for flag in ["-Wp,-MMD", "-Wp,-MD"] {
            let parsed = wp_args_for_family(
                &[program, flag, "-c", "unit.c", "-o", "out.o"],
                Some(crate::probe::ProbedFamily::Gnu),
            );
            assert!(!parsed.refuse_reasons(&[]).is_empty(), "{program} {flag}");
        }
    }
}

#[cfg(unix)]
#[test]
fn wp_depfiles_use_the_probed_family_of_cc_aliases() {
    for name in ["cc", "c++"] {
        for (marker, family) in [
            ("KACHE_PROBE_GNU", Some(crate::probe::ProbedFamily::Gnu)),
            ("KACHE_PROBE_CLANG", Some(crate::probe::ProbedFamily::Clang)),
            ("unknown", None),
        ] {
            let root = tempfile::tempdir().unwrap();
            let program = root.path().join(name);
            kache_fs::testutil::write_executable(
                &program,
                format!("#!/bin/sh\nprintf '%s\\n' '{marker}'\n"),
            );
            let cache = root.path().join("cache");
            let env = InvocationEnv::from_parts(
                [("KACHE_CACHE_DIR", cache.as_os_str())],
                Some(root.path().to_owned()),
                None,
                root.path().to_owned(),
            );
            for flag in ["-Wp,-MD,u.d", "-Wp,-MMD,u.d", "-Wp,-MD", "-Wp,-MMD"] {
                let parsed = CcArgs::parse_for(
                    &s(&[
                        program.to_str().unwrap(),
                        flag,
                        "-c",
                        "unit.c",
                        "-o",
                        "out.o",
                    ]),
                    &env,
                )
                .unwrap();
                assert_eq!(parsed.probed_family, family);
                let safe = family.is_some()
                    && (flag.ends_with(",u.d")
                        || family == Some(crate::probe::ProbedFamily::Clang));
                assert_eq!(
                    parsed.refuse_reasons(&[]).is_empty(),
                    safe,
                    "{name} {marker} {flag}"
                );
                if safe {
                    assert_eq!(
                        parsed.depinfo_output_path(),
                        Some(PathBuf::from(if flag.ends_with(",u.d") {
                            "u.d"
                        } else {
                            "out.d"
                        }))
                    );
                    assert_eq!(
                        parsed.depinfo.as_ref().unwrap().targets,
                        if family == Some(crate::probe::ProbedFamily::Gnu) {
                            vec![("unit.o".into(), false)]
                        } else {
                            vec![]
                        }
                    );
                }
            }
        }
    }
}
#[test]
fn dependency_output_env_refuses_gcc_but_preserves_clang() {
    let root = tempfile::tempdir().unwrap();
    for variable in ["DEPENDENCIES_OUTPUT", "SUNPRO_DEPENDENCIES"] {
        for value in ["u.d", "u.d custom-target", "", "missing/u.d target"] {
            let env = InvocationEnv::from_parts(
                [(variable, value)],
                Some(root.path().to_owned()),
                None,
                root.path().to_owned(),
            );
            for program in ["gcc", "g++", "cc"] {
                let parsed = CcArgs::parse_for(&s(&[program, "-c", "u.c", "-o", "u.o"]), &env).unwrap();
                assert!(
                    parsed.refuse_reasons(&[]).iter().any(|reason| reason.description().contains(variable)),
                    "{program} must pass through with {variable}={value:?}",
                );
            }
            let parsed = CcArgs::parse_for(&s(&["clang", "-c", "u.c", "-o", "u.o"]), &env).unwrap();
            assert!(parsed.refuse_reasons(&[]).is_empty());
        }
    }
    let env = InvocationEnv::from_parts(
        std::iter::empty::<(&str, &str)>(),
        Some(root.path().to_owned()),
        None,
        root.path().to_owned(),
    );
    let parsed = CcArgs::parse_for(&s(&["gcc", "-c", "u.c", "-o", "u.o"]), &env).unwrap();
    assert!(parsed.refuse_reasons(&[]).is_empty());
}

#[test]
fn trailing_language_options_distinguish_driver_diagnostics() {
    let raw = |args: &[&str]| {
        cc_raw_flags_for_key(&CcArgs::parse(&s(args)).unwrap(), &[])
    };
    let plain = ["gcc", "-c", "u.c", "-o", "a.o"];
    let trailing = ["gcc", "-c", "u.c", "-o", "b.o", "-x", "c"];
    assert_ne!(raw(&plain), raw(&trailing));
    assert_ne!(raw(&trailing), raw(&["gcc", "-x", "c", "-c", "u.c", "-o", "b.o"]));
    assert_ne!(raw(&plain), raw(&["gcc", "-c", "u.c", "-xc++"]));
    assert_ne!(raw(&trailing), raw(&["gcc", "-c", "u.c", "-o", "b.o", "-x", "c++"]));
    assert_eq!(raw(&trailing), raw(&["gcc", "-c", "u.c", "-o", "a.o", "-x", "c"]));
    assert_eq!(raw(&plain), raw(&["gcc", "-c", "u.c", "-o", "-xc.o"]));
    assert_eq!(raw(&trailing), raw(&["gcc", "-o", "other.o", "-c", "u.c", "-x", "c"]));
    assert_eq!(raw(&trailing), raw(&["gcc", "-c", "u.c", "-x", "c"]));
    assert_ne!(raw(&["gcc", "-c", "u.c", "-x", "c", "-x", "c++"]), raw(&["gcc", "-c", "u.c", "-x", "c++", "-x", "c"]));
    let parsed = CcArgs::parse(&s(&["gcc", "-c", "u.c", "-x", "c++"])).unwrap();
    assert_eq!(build_preprocess_args(&parsed), s(&["-E", "u.c", "-x", "c++"]));
}

#[test]
fn leading_language_options_do_not_add_raw_key_material() {
    let raw = |args: &[&str]| {
        cc_raw_flags_for_key(&CcArgs::parse(&s(args)).unwrap(), &[])
    };
    let leading = raw(&["gcc", "-x", "c", "u.c", "-c"]);
    assert!(leading.is_empty());
    assert_eq!(leading, raw(&["gcc", "-o", "other.o", "-x", "c", "u.c", "-c"]));
    assert_eq!(leading, raw(&["gcc", "-c", "-o", "other.o", "-x", "c", "u.c"]));
    assert!(raw(&["gcc", "-x", "c++", "foo.cpp", "-c"]).is_empty());
    assert!(raw(&["gcc", "-x", "c", "first.c", "-x", "c++", "last.cpp", "-c"]).is_empty());
}

#[test]
fn cc_time_macro_scan_fails_closed_on_hidden_identifiers_and_pastes() {
    for bytes in [
        b"__DATE__".as_slice(), b"__TIME__", b"__TIMESTAMP__",
        b"#define JOIN(a,b) a##b", b"a%:%:b", b"??=define X 1",
        b"__TI\\\nME__", b"__TI\\ \r\nME__", b"__T\\u0049ME__",
        b"non-ascii: \xff", b"binary\0input",
    ] {
        assert!(cc_may_reference_time_macro(bytes), "{bytes:?}");
    }
    for bytes in [b"".as_slice(), b"int value;", b"#define COMMON_SCALE 3\n"] {
        assert!(!cc_may_reference_time_macro(bytes), "{bytes:?}");
    }
}

#[test]
fn opaque_driver_keys_retire_legacy_artifacts_without_changing_native_keys() {
    let mut legacy = blake3::Hasher::new();
    legacy.update(b"compiler_version:clang version 18\n");
    let old_key = legacy.finalize();
    let mut native = legacy.clone();
    cc_hash_driver_policy(&mut native, true);
    assert_eq!(native.finalize(), old_key);
    let mut opaque = legacy;
    cc_hash_driver_policy(&mut opaque, false);
    assert_ne!(opaque.finalize(), old_key);
}

#[test]
fn cc_time_macro_scan_requires_a_complete_readable_native_read_set() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let env = InvocationEnv::from_parts([("PATH", "/usr/bin:/bin")], Some(root.into()), None, root.into());
    let parsed = CcArgs::parse_for(&s(&["cc", "-c", "unit.c"]), &env).unwrap();
    let mut driver = crate::probe::ResolvedConfig {
        native_driver: true,
        schema_version: crate::probe::PROBE_SCHEMA_VERSION,
        prober: "cc".into(),
        compiler_name: "cc".into(),
        version_line: "clang version 14".into(),
        resolved_tokens: Some(Vec::new()),
        host_version_line: None,
    };
    let hasher = crate::cache_key::FileHasher::new();
    let dep = root.join("inputs.d");
    let scan = |driver: &crate::probe::ResolvedConfig| {
        cc_time_macro_free_inputs(&parsed, Some(driver), Some(&dep), &hasher)
    };
    assert!(scan(&driver).is_none());
    fs::write(&dep, "out: unit.c value.h\n").unwrap();
    fs::write(root.join("unit.c"), "#include \"value.h\"\nint x;\n").unwrap();
    assert!(scan(&driver).is_none());
    fs::write(root.join("value.h"), "#define VALUE 42\n").unwrap();
    assert_eq!(scan(&driver).unwrap().len(), 2);
    driver.resolved_tokens = Some(s(&["-fdebug-compilation-dir=<path>", "-D", "VALUE=42"]));
    assert_eq!(scan(&driver).unwrap().len(), 2);
    driver.native_driver = false;
    assert!(scan(&driver).is_none());
    driver.native_driver = true;
    for args in [
        s(&["-DVALUE=__TIME__"]), s(&["-D", "VALUE=<path>"]),
        s(&["-include-pch", "value.pch"]), s(&["-imacros", "value.h"]),
        s(&["-fmodules"]), s(&["-fplugin=plugin.so"]), s(&["-Xclang", "-load"]),
        s(&["-specs=driver.specs"]), s(&["-finput-charset=UTF-7"]), s(&["@flags.rsp"]),
    ] {
        driver.resolved_tokens = Some(args);
        assert!(scan(&driver).is_none(), "{:?}", driver.resolved_tokens);
    }
    driver.resolved_tokens = None;
    assert!(scan(&driver).is_none());
    driver.resolved_tokens = Some(Vec::new());
    fs::write(&dep, "out: value.h\n").unwrap();
    assert!(scan(&driver).is_none());
    fs::write(&dep, "invalid dependency data").unwrap();
    assert!(scan(&driver).is_none());
}

#[test]
fn unpinned_captured_keys_require_a_complete_proof_or_expansion() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent"), ("KACHE_CACHE_DIR", root.to_str().unwrap())],
        Some(root.into()), None, root.into(),
    );
    let parsed = CcArgs::parse_for(&s(&["clang", "-c", "unit.c"]), &env).unwrap();
    let mut driver = crate::probe::ResolvedConfig {
        native_driver: true,
        schema_version: crate::probe::PROBE_SCHEMA_VERSION,
        prober: "cc".into(), compiler_name: "clang".into(),
        version_line: "clang version 14".into(),
        resolved_tokens: Some(Vec::new()), host_version_line: None,
    };
    let hasher = crate::cache_key::FileHasher::new();
    let compiler = CcCompiler::new();
    let dep = root.join("inputs.d");
    fs::write(&dep, "out: unit.c value.h\n").unwrap();
    fs::write(root.join("unit.c"), "#include \"value.h\"\nint x;\n").unwrap();
    fs::write(root.join("value.h"), "#define VALUE 42\n").unwrap();
    let check = |driver: &crate::probe::ResolvedConfig| {
        let fingerprints = compiler.captured_inputs(&parsed, &dep, &hasher).unwrap();
        cc_captured_key_discovery(&parsed, driver, CcCapturedInputs {
            fingerprints, path_bound: false, inputs_changed: false,
        }, &[], &hasher)
    };
    assert!(cc_time_macro_free_sources(&parsed, &driver, &hasher));
    assert!(matches!(check(&driver), CcKeyDiscovery::Captured(_)));
    driver.native_driver = false;
    assert!(!cc_time_macro_free_sources(&parsed, &driver, &hasher));
    assert!(matches!(check(&driver), CcKeyDiscovery::CapturedExpansion(_)));
    driver.native_driver = true;
    driver.resolved_tokens = Some(s(&["-DVALUE=__TIME__"]));
    assert!(!cc_time_macro_free_sources(&parsed, &driver, &hasher));
    assert!(matches!(check(&driver), CcKeyDiscovery::CapturedExpansion(_)));
    driver.resolved_tokens = Some(Vec::new());
    for text in ["__DATE__", "__TIME__", "__TIMESTAMP__", "#define JOIN(a,b) a##b"] {
        fs::write(root.join("value.h"), text).unwrap();
        assert!(matches!(check(&driver), CcKeyDiscovery::CapturedExpansion(_)));
    }
    assert!(matches!(cc_captured_key_discovery(&parsed, &driver, CcCapturedInputs {
        fingerprints: Vec::new(), path_bound: false, inputs_changed: false,
    }, &[], &hasher), CcKeyDiscovery::CapturedExpansion(_)));
    fs::write(root.join("unit.c"), "const char *t = __TIME__;\n").unwrap();
    assert!(!cc_time_macro_free_sources(&parsed, &driver, &hasher));
    fs::remove_file(root.join("unit.c")).unwrap();
    assert!(!cc_time_macro_free_sources(&parsed, &driver, &hasher));
    assert!(compiler.pending_preprocess_memo.borrow().is_none());
}

#[test]
fn forwarded_macro_operands_are_accepted_and_other_forwarding_refuses() {
    for program in ["gcc", "clang"] {
        for args in [
            &["-Wp,-DVALUE=1"][..],
            &["-Wp,-DVALUE=1,-UOTHER"],
            &["-Xpreprocessor", "-DVALUE=1"],
            &["-Xpreprocessor", "-UVALUE"],
        ] {
            let argv = [&[program][..], args, &["-c", "unit.c", "-o", "out.o"]].concat();
            let parsed = wp_args_for_family(&argv, Some(crate::probe::ProbedFamily::Gnu));
            assert!(parsed.refuse_reasons(&[]).is_empty(), "{argv:?}: {:?}", parsed.refuse_reasons(&[]));
        }
        for args in [
            &["-Xpreprocessor", "-MD"][..],
            &["-Xpreprocessor", "-include"],
            &["-c", "unit.c", "-o", "out.o", "-Xpreprocessor"],
        ] {
            let argv = [&[program][..], args, &["-c", "unit.c", "-o", "out.o"]].concat();
            let parsed = wp_args_for_family(&argv, Some(crate::probe::ProbedFamily::Gnu));
            assert!(!parsed.refuse_reasons(&[]).is_empty(), "{argv:?}");
        }
    }
}

#[test]
fn debug_detail_and_charset_flags_are_cached() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    for flag in [
        "-gno-column-info", "-gcolumn-info", "-gline-tables-only", "-gline-directives-only", "-gmlt",
        "-fshort-wchar", "-fno-short-wchar", "-finput-charset=UTF-8", "-finput-charset=utf8",
        "-fexec-charset=ISO-8859-1", "-fwide-exec-charset=UTF-32LE",
    ] {
        let parsed = CcArgs::parse_for(&s(&["gcc", flag, "-c", "unit.c", "-o", "out.o"]), &env).unwrap();
        assert!(parsed.refuse_reasons(&[]).is_empty(), "{flag}: {:?}", parsed.refuse_reasons(&[]));
        assert_eq!(classify_cc_flag(flag, Dialect::Gnu), Some(FlagClass::RawKeyed), "{flag}");
    }
    for flag in ["-finput-charset=ISO-8859-1", "-finput-charset=UTF-16"] {
        let parsed = CcArgs::parse_for(&s(&["gcc", flag, "-c", "unit.c", "-o", "out.o"]), &env).unwrap();
        assert!(!parsed.refuse_reasons(&[]).is_empty(), "{flag}");
    }
}

#[test]
fn cpu_selection_is_probe_captured_and_does_not_refuse() {
    for flag in ["-mcpu=apple-m1", "-mcpu=cortex-a72", "-mcpu=native"] {
        assert_eq!(classify_cc_flag(flag, Dialect::Gnu), Some(FlagClass::CapturedByProbe), "{flag}");
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", "-O2", flag]);
        assert!(!descs.iter().any(|d| d.contains("unsupported flag")), "{flag} refused: {descs:?}");
    }
}

#[test]
fn distribution_hardening_flags_are_probe_captured() {
    for flag in [
        "-fno-plt", "-fplt", "-fcf-protection", "-fcf-protection=full", "-fcf-protection=none",
        "-fzero-call-used-regs=all", "-fzero-call-used-regs=used-gpr", "-mno-red-zone", "-mred-zone",
        "-fharden-compares", "-fharden-conditional-branches",
    ] {
        assert_eq!(classify_cc_flag(flag, Dialect::Gnu), Some(FlagClass::CapturedByProbe), "{flag}");
    }
    for flag in ["-fcf-protection=bogus", "-fzero-call-used-regs="] {
        assert_eq!(classify_cc_flag(flag, Dialect::Gnu), None, "{flag}");
    }
}

#[test]
fn operands_under_an_explicit_language_are_sources_until_x_none() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    let sources = |args: &[&str]| CcArgs::parse_for(&s(args), &env).unwrap().sources;
    assert_eq!(sources(&["gcc", "-x", "c", "-c", "unit.src", "-o", "u.o"]), [PathBuf::from("unit.src")]);
    assert_eq!(sources(&["gcc", "-xc++", "-c", "unit", "-o", "u.o"]), [PathBuf::from("unit")]);
    assert!(sources(&["gcc", "-x", "c", "-x", "none", "-c", "unit.src", "-o", "u.o"]).is_empty());
    assert!(sources(&["gcc", "-c", "unit.src", "-o", "u.o"]).is_empty());
    let parsed = CcArgs::parse_for(&s(&["gcc", "-x", "c++", "-x", "none", "-c", "unit.c", "-o", "u.o"]), &env).unwrap();
    assert_eq!(parsed.sources, [PathBuf::from("unit.c")]);
    assert!(parsed.refuse_reasons(&[]).is_empty(), "{:?}", parsed.refuse_reasons(&[]));
}

#[test]
fn time_check_ignores_only_the_definitions_it_injected() {
    let original = b"int x;\n# 0 \"<command-line>\"\n#define A 1\n# 1 \"u.c\"\nint y;\n".to_vec();
    let mut checked = original.clone();
    let at = original.windows(10).position(|w| w == b"#define A ").unwrap() + b"#define A 1\n".len();
    checked.splice(at..at, b"#define __DATE__ \"kache-unpinned-date\"\n# 0 \"<command-line>\"\n#define __TIME__ \"kache-unpinned-time\"\n# 0 \"<command-line>\"\n".iter().copied());
    assert_eq!(cc_without_pinned_time_definitions(&checked), original);
    let expanded = b"const char *t = \"kache-unpinned-time\";\n";
    assert_eq!(cc_without_pinned_time_definitions(expanded), expanded);
    assert_eq!(cc_without_pinned_time_definitions(b"#define __TIME__ \"other\"\n"), b"#define __TIME__ \"other\"\n");
}

#[test]
fn preprocessed_inputs_are_keyed_by_their_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    let hasher = crate::cache_key::FileHasher::new();
    let hash = |args: &[&str]| {
        let parsed = CcArgs::parse_for(&s(args), &env).unwrap();
        preprocess_hash(&parsed, &[], &hasher, None).unwrap()
    };
    fs::write(dir.path().join("u.i"), "int main(void) { return 3; }\n").unwrap();
    fs::write(dir.path().join("u.pp"), "int main(void) { return 3; }\n").unwrap();
    let first = hash(&["gcc", "-c", "u.i", "-o", "u.o"]);
    assert_eq!(first.fingerprints.as_ref().map(Vec::len), Some(1));
    assert_eq!(hash(&["gcc", "-x", "cpp-output", "-c", "u.pp", "-o", "u.o"]).hash, first.hash);
    fs::write(dir.path().join("u.i"), "int main(void) { return 4; }\n").unwrap();
    assert_ne!(hash(&["gcc", "-c", "u.i", "-o", "u.o"]).hash, first.hash);
    assert!(cc_preprocessed_input(&CcArgs::parse_for(&s(&["gcc", "-x", "c", "-c", "u.i"]), &env).unwrap()).is_none());
    assert!(cc_preprocessed_input(&CcArgs::parse_for(&s(&["gcc", "-x", "none", "-c", "u.i"]), &env).unwrap()).is_some());
}

#[test]
fn module_interface_production_names_its_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    let parsed = CcArgs::parse_for(&s(&["clang++", "-std=c++20", "--precompile", "m.cppm", "-o", "m.pcm"]), &env).unwrap();
    let reasons = format!("{:?}", parsed.refuse_reasons(&[]));
    assert!(reasons.contains("--precompile"), "{reasons}");
    let link = CcArgs::parse_for(&s(&["clang", "a.o", "-o", "app"]), &env).unwrap();
    assert!(format!("{:?}", link.refuse_reasons(&[])).contains("link mode"));
}

#[test]
fn direct_keying_excludes_preprocessed_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    for args in [
        &["clang", "-c", "unit.i"][..], &["clang", "-c", "unit.ii"], &["clang", "-c", "unit.mi"],
        &["clang", "-x", "c++-cpp-output", "-c", "unit.pp"], &["clang", "-x", "cpp-output", "-c", "unit.c"],
    ] {
        let parsed = CcArgs::parse_for(&s(args), &env).unwrap();
        assert!(!cc_direct_key_shape_ok(&parsed), "{args:?}");
    }
}

#[test]
fn direct_keying_excludes_assembler_sources_and_language_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    let parse = |source: &str| CcArgs::parse_for(&s(&["clang", "-c", source]), &env).unwrap();
    assert!(cc_direct_key_shape_ok(&parse("unit.c")));
    for source in ["unit.s", "unit.S", "unit.sx", "unit.SX", "unit.asm", "unit.ASM"] {
        assert!(!cc_direct_key_shape_ok(&parse(source)), "{source}");
    }
    for language in ["assembler", "assembler-with-cpp"] {
        let parsed = CcArgs::parse_for(
            &s(&["clang", "-x", language, "-c", "unit.c"]), &env,
        ).unwrap();
        assert!(!cc_direct_key_shape_ok(&parsed), "{language}");
    }
}

#[test]
fn captured_expansion_requires_the_same_read_set_and_retains_path_binding() {
    let root = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(root.path().into()), None, root.path().into(),
    );
    let parsed = CcArgs::parse_for(&s(&["clang", "-c", "unit.c"]), &env).unwrap();
    fs::write(root.path().join("unit.c"), "int value;\n").unwrap();
    let dep = root.path().join("inputs.d");
    fs::write(&dep, "out: unit.c\n").unwrap();
    let compiler = CcCompiler::new();
    let inputs = || compiler.captured_inputs(&parsed, &dep, &crate::cache_key::FileHasher::new()).unwrap();
    let captured = CcCapturedInputs {
        fingerprints: inputs(), path_bound: true, inputs_changed: false,
    };
    let mut expansion = PreprocessHash {
        hash: "expansion".into(), path_bound: false,
        fingerprints: Some(inputs()), timestamp_sensitive: false,
    };
    cc_validate_captured_expansion(&captured, &mut expansion).unwrap();
    assert!(expansion.path_bound);
    assert_eq!(expansion.hash, "expansion");
    fs::write(root.path().join("unit.c"), "int different;\n").unwrap();
    expansion.fingerprints = Some(inputs());
    assert!(cc_validate_captured_expansion(&captured, &mut expansion).is_err());
    expansion.fingerprints = Some(Vec::new());
    assert!(cc_validate_captured_expansion(&captured, &mut expansion).is_err());
    expansion.fingerprints = None;
    assert!(cc_validate_captured_expansion(&captured, &mut expansion).is_err());
}

#[test]
fn captured_keys_expand_headers_whose_contents_spell_mapped_roots() {
    let root = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent"), ("KACHE_BASE_DIR", root.path().to_str().unwrap())],
        Some(root.path().into()), None, root.path().into(),
    );
    let parsed = CcArgs::parse_for(&s(&["clang", "-c", "unit.c"]), &env).unwrap();
    let driver = crate::probe::ResolvedConfig {
        native_driver: true, schema_version: crate::probe::PROBE_SCHEMA_VERSION,
        prober: "cc".into(), compiler_name: "clang".into(),
        version_line: "clang version 14".into(),
        resolved_tokens: Some(Vec::new()), host_version_line: None,
    };
    fs::write(root.path().join("unit.c"), "#include \"value.h\"\nint n = sizeof(VALUE);\n").unwrap();
    let dep = root.path().join("unit.d");
    fs::write(&dep, "unit.o: unit.c value.h\n").unwrap();
    let check = |text: &str, mapped: bool| {
        fs::write(root.path().join("value.h"), text).unwrap();
        let hasher = crate::cache_key::FileHasher::new();
        let fingerprints = CcCompiler::new().captured_inputs(&parsed, &dep, &hasher).unwrap();
        assert_eq!(fingerprints.iter().any(|input| input.content != input.mapped), mapped);
        cc_captured_key_discovery(&parsed, &driver, CcCapturedInputs {
            fingerprints, path_bound: false, inputs_changed: false,
        }, &[], &hasher)
    };
    assert!(matches!(check("#define VALUE 1\n", false), CcKeyDiscovery::Captured(_)));
    assert!(matches!(check(
        &format!("#define VALUE \"{}/value.h\"\n", root.path().display()), true,
    ), CcKeyDiscovery::CapturedExpansion(_)));
}

#[test]
fn macro_operands_spelling_mapped_roots_require_expansion() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_str().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent"), ("KACHE_BASE_DIR", root)], Some(dir.path().into()), None, dir.path().into(),
    );
    let driver = |tokens: &[String]| crate::probe::ResolvedConfig {
        native_driver: true, schema_version: crate::probe::PROBE_SCHEMA_VERSION,
        prober: "cc".into(), compiler_name: "clang".into(),
        version_line: "clang version 14".into(),
        resolved_tokens: Some(tokens.to_vec()), host_version_line: None,
    };
    let rooted = format!("ROOT=\"{root}/asset\"");
    let plain = s(&["clang", "-c", "unit.c", "-DVALUE=1"]);
    let maps = cc_prefix_maps(&CcArgs::parse_for(&plain, &env).unwrap(), &[]);
    let spells = |args: &[String], tokens: &[String]| {
        cc_macro_operands_spell_roots(&CcArgs::parse_for(args, &env).unwrap(), &driver(tokens), &maps)
    };
    assert!(!spells(&plain, &s(&["-D", "VALUE=1", "-I", &format!("{root}/include")])));
    assert!(spells(&s(&["clang", "-c", "unit.c", &format!("-D{rooted}")]), &[]));
    assert!(spells(&s(&["clang", "-c", "unit.c", "-D", &rooted]), &[]));
    assert!(spells(&plain, &s(&["-D", &rooted])));
    assert!(spells(&plain, &s(&[&format!("-U{rooted}")])));

    fs::write(dir.path().join("unit.c"), "int n = 1;\n").unwrap();
    let dep = dir.path().join("unit.d");
    fs::write(&dep, "unit.o: unit.c\n").unwrap();
    let hasher = crate::cache_key::FileHasher::new();
    let parsed = CcArgs::parse_for(&plain, &env).unwrap();
    let discovery = |tokens: &[String]| cc_captured_key_discovery(
        &parsed, &driver(tokens),
        CcCapturedInputs {
            fingerprints: CcCompiler::new().captured_inputs(&parsed, &dep, &hasher).unwrap(),
            path_bound: false, inputs_changed: false,
        },
        &maps, &hasher,
    );
    assert!(matches!(discovery(&s(&["-D", "VALUE=1"])), CcKeyDiscovery::Captured(_)));
    assert!(matches!(discovery(&s(&["-D", &rooted])), CcKeyDiscovery::CapturedExpansion(_)));
}

#[test]
fn header_availability_uses_each_clients_relative_paths_and_include_environment() {
    let root = tempfile::tempdir().unwrap();
    let mut clients = Vec::new();
    for name in ["first", "second"] {
        let cwd = root.path().join(name);
        fs::create_dir_all(cwd.join("src")).unwrap();
        fs::create_dir(cwd.join("include")).unwrap();
        fs::write(
            cwd.join("src/unit.c"),
            "#if __has_include(<optional.h>)\n#endif\nint x;\n",
        )
        .unwrap();
        let env =
            InvocationEnv::from_parts([("CPATH", "include")], Some(cwd.clone()), None, cwd.clone());
        let parsed =
            CcArgs::parse_for(&s(&["cc", "-c", "src/unit.c", "-o", "unit.o"]), &env).unwrap();
        clients.push((cwd, parsed));
    }
    fs::write(clients[0].0.join("include/optional.h"), "/* present */\n").unwrap();
    let inputs = [PathBuf::from("src/unit.c")];
    let digests = std::thread::scope(|threads| {
        clients
            .iter()
            .map(|(cwd, parsed)| {
                let inputs = &inputs;
                threads.spawn(move || {
                    let names =
                        cc_shadowing_names(parsed, inputs, &[], &crate::cache_key::FileHasher::new())
                            .unwrap();
                    assert_eq!(names.probes.len(), 1);
                    assert!(
                        names.probes[0]
                            .candidates
                            .contains(&cwd.join("include/optional.h"))
                    );
                    assert!(
                        names.probes[0]
                            .candidates
                            .iter()
                            .all(|path| path.is_absolute())
                    );
                    digest_cc_shadowing_names(parsed, &names).unwrap()
                })
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_ne!(digests[0], digests[1]);
    fs::write(
        clients[1].0.join("include/optional.h"),
        "/* now present */\n",
    )
    .unwrap();
    assert_ne!(
        digest_cc_include_shadowing(&clients[1].1, &inputs).unwrap(),
        digests[1]
    );
}

#[cfg(unix)]
#[test]
fn concurrent_clients_preprocess_and_compile_with_their_own_context() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let snapshot = |root: &Path, token: &str, epoch: &str| {
        let root = root.canonicalize().unwrap();
        for name in ["bin", "home", "tmp"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        fs::write(root.join("unit.c"), "int x;\n").unwrap();
        kache_fs::testutil::write_executable(
            &root.join("bin/client-cc"),
            r#"#!/bin/sh
mode=compile
out=unit.o
dep=
while [ "$#" -gt 0 ]; do
    case "$1" in
        -E) mode=preprocess ;;
        -o) out=$2; shift ;;
        -MF) dep=$2; shift ;;
    esac
    shift
done
printf '%s\n' "$CLIENT_TOKEN" "$SOURCE_DATE_EPOCH" "$HOME" "$TMPDIR" "$PWD" > "$mode.context"
if [ -n "$dep" ]; then
    printf 'unit.o: unit.c\n' > "$dep"
    printf '%s' "$dep" > "$mode.dep-location"
fi
if [ "$mode" = preprocess ]; then
    test "$KACHE_CC_KEY_PROBE" = 1 || exit 7
    printf 'int x = %s;\n' "$CLIENT_TOKEN"
else
    printf '%s:%s' "$CLIENT_TOKEN" "$SOURCE_DATE_EPOCH" > "$out"
fi
"#,
        );
        let home = root.join("home");
        let temp = root.join("tmp");
        InvocationEnv::from_parts(
            [
                ("PATH", "bin".into()),
                ("CLIENT_TOKEN", token.into()),
                ("SOURCE_DATE_EPOCH", epoch.into()),
                ("HOME", home.as_os_str().to_owned()),
                ("TMPDIR", temp.as_os_str().to_owned()),
            ],
            Some(root.to_path_buf()),
            Some(home),
            temp,
        )
    };
    let first_env = snapshot(first.path(), "11", "13");
    let second_env = snapshot(second.path(), "29", "31");
    let compile = |env: &InvocationEnv| {
        let compiler = CcCompiler::new().with_invocation_env(env);
        let argv = s(&["client-cc", "-c", "unit.c", "-o", "unit.o"]);
        let parsed = compiler.parse(&argv).unwrap();
        assert_eq!(parsed.program, "client-cc");
        assert_eq!(parsed.rest, argv[1..]);
        assert_eq!(parsed.sources, vec![PathBuf::from("unit.c")]);
        let maps = cc_prefix_maps(&parsed, &[]);
        let expansion =
            preprocess_hash(&parsed, &maps, &crate::cache_key::FileHasher::new(), None).unwrap();
        let token = env.var("CLIENT_TOKEN").unwrap();
        let epoch = env.var("SOURCE_DATE_EPOCH").unwrap();
        assert_eq!(
            expansion.hash,
            blake3::hash(format!("int x = {token};\n").as_bytes())
                .to_hex()
                .to_string()
        );
        let root = env.cwd().unwrap();
        let private_depfile = fs::read_to_string(root.join("preprocess.dep-location")).unwrap();
        assert!(Path::new(&private_depfile).starts_with(env.temp_dir()));
        let result = compiler.execute(&parsed).unwrap();
        assert_eq!(result.exit_code, 0, "{}", result.stderr);
        assert_eq!(
            fs::read_to_string(root.join("unit.o")).unwrap(),
            format!("{token}:{epoch}")
        );
        assert_eq!(result.artifacts.outputs().len(), 1);
        assert_eq!(result.artifacts.outputs()[0].path, root.join("unit.o"));
        let expected = format!(
            "{token}\n{epoch}\n{}\n{}\n{}\n",
            env.home_dir().unwrap().display(),
            env.temp_dir().display(),
            root.display()
        );
        for stage in ["preprocess", "compile"] {
            assert_eq!(
                fs::read_to_string(root.join(format!("{stage}.context"))).unwrap(),
                expected
            );
        }
        expansion.hash
    };
    let (left, right) = std::thread::scope(|scope| {
        let left = scope.spawn(|| compile(&first_env));
        let right = scope.spawn(|| compile(&second_env));
        (left.join().unwrap(), right.join().unwrap())
    });
    assert_ne!(
        left, right,
        "the expansion must depend on the requesting client's environment"
    );
}

fn s(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

#[test]
fn cc_flags_dep_info_is_gnu_only() {
    use crate::compiler::flags::{Dialect, FlagClass};
    // The `-MM?D|-M[FTQPG]` gnu dep-info row is tagged Gnu-only.
    // Under Gnu every spelling is inert (NoObjectEffect).
    for flag in ["-MD", "-MMD", "-MT", "-MF", "-MQ", "-MP", "-MG"] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            Some(FlagClass::NoObjectEffect),
            "{flag} should be inert dep-info under Gnu"
        );
    }
    // Under Cl:
    // - `-MD` and `-MT` are CRT-selection flags, classified as
    //   CapturedByProbe by the Layer 2 cl rows. They must NOT refuse.
    for flag in ["-MD", "-MT"] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Cl),
            Some(FlagClass::CapturedByProbe),
            "{flag} should be CapturedByProbe under Cl (CRT selection)"
        );
    }
    // - The rest (`-MMD`, `-MF`, `-MQ`, `-MP`, `-MG`) have no
    //   cl-specific row and still refuse (return None) under Cl.
    for flag in ["-MMD", "-MF", "-MQ", "-MP", "-MG"] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Cl),
            None,
            "{flag} must refuse under Cl (no cl-specific row)"
        );
    }
    // a dialect-less row still classifies under both
    assert_eq!(
        classify_cc_flag("-DFOO", Dialect::Cl),
        Some(FlagClass::PreprocessorCaptured)
    );
}

#[test]
fn clang_cl_flag_classification() {
    use crate::compiler::flags::{Dialect, FlagClass};
    let cl = Dialect::Cl;
    // codegen → CapturedByProbe (keyed via -###).
    // Note: bare -O1/-O2 stay ModeledInKey under Cl — the earlier
    // dialect-agnostic `-O[0-3sz]?` CC_FLAGS row matches them first.
    // The /Onn forms, -Od, and -Ox fall through to the cl regex →
    // CapturedByProbe. Both mechanisms key the level (no collision).
    for f in [
        "-guard:cf,nochecks",
        "-Gy",
        "-Gw",
        "-Oy",
        "/Oy",
        "-Oy-",
        "-Zl",
        "/fp:fast",
        "/clang:-fno-finite-math-only",
        "-fms-compatibility-version=19.50",
        "-MD",
        "-MT",
        "/MD",
        "/O2",
    ] {
        assert_eq!(
            classify_cc_flag(f, cl),
            Some(FlagClass::CapturedByProbe),
            "{f}"
        );
    }
    // output + ignored → NoObjectEffect (accepted, not keyed)
    for f in ["-Fofoo.obj", "/Fofoo.obj", "-Zc:inline", "/Wall", "/W4"] {
        assert_eq!(
            classify_cc_flag(f, cl),
            Some(FlagClass::NoObjectEffect),
            "{f}"
        );
    }
    // standard → ModeledInKey; forced include → PreprocessorCaptured
    assert_eq!(
        classify_cc_flag("-std:c++20", cl),
        Some(FlagClass::ModeledInKey)
    );
    assert_eq!(
        classify_cc_flag("-FIfoo.h", cl),
        Some(FlagClass::PreprocessorCaptured)
    );
    // gnu unaffected: -MD is still inert dep-info under Gnu
    assert_eq!(
        classify_cc_flag("-MD", Dialect::Gnu),
        Some(FlagClass::NoObjectEffect)
    );
}

#[test]
fn parse_records_tool_family() {
    let gnu = CcArgs::parse(&s(&["gcc", "-c", "a.c"])).unwrap();
    assert_eq!(gnu.family, ToolFamily::Gnu);
    let cl = CcArgs::parse(&s(&["clang-cl.exe", "-c", "a.c"])).unwrap();
    assert_eq!(cl.family, ToolFamily::ClangCl);
}

#[test]
fn tool_family_detects_clang_cl_and_dialects() {
    use crate::compiler::flags::Dialect;
    let f = |prog: &str, rest: &[&str]| ToolFamily::detect(prog, &s(rest));

    assert_eq!(f("clang-cl", &[]), ToolFamily::ClangCl);
    assert_eq!(f("clang-cl.exe", &[]), ToolFamily::ClangCl);
    assert_eq!(f(r"C:\VS\bin\clang-cl.EXE", &[]), ToolFamily::ClangCl);
    assert_eq!(f("clang", &["--driver-mode=cl"]), ToolFamily::ClangCl);
    assert_eq!(f("clang", &[]), ToolFamily::Clang);
    assert_eq!(f("clang++-17", &[]), ToolFamily::Clang);
    assert_eq!(f("clang-15", &[]), ToolFamily::Clang);
    assert_eq!(f("aarch64-linux-gnu-clang", &[]), ToolFamily::Clang);
    assert_eq!(
        f("armv7a-linux-androideabi21-clang++-18", &[]),
        ToolFamily::Clang
    );
    assert_eq!(f("clang-cl-17", &[]), ToolFamily::ClangCl);
    assert_eq!(f("x86_64-w64-mingw32-clang-cl", &[]), ToolFamily::ClangCl);
    assert_eq!(f("gcc", &[]), ToolFamily::Gnu);
    assert_eq!(f("arm-linux-gnueabihf-gcc", &[]), ToolFamily::Gnu);
    assert_eq!(f("/usr/bin/cc", &[]), ToolFamily::Gnu);
    assert_eq!(f("g++", &[]), ToolFamily::Gnu);

    assert_eq!(ToolFamily::Gnu.dialect(), Dialect::Gnu);
    assert_eq!(ToolFamily::Clang.dialect(), Dialect::Gnu);
    assert_eq!(ToolFamily::ClangCl.dialect(), Dialect::Cl);
}

// ── dialect-aware parser ─────────────────────────────────────

#[test]
fn clang_cl_output_and_std_parse() {
    use crate::compiler::flags::Dialect;
    let p = CcArgs::parse(&s(&[
        "clang-cl",
        "-c",
        "-Fobuild\\foo.obj",
        "-std:c++20",
        "foo.c",
    ]))
    .unwrap();
    assert_eq!(p.family.dialect(), Dialect::Cl);
    assert_eq!(p.output.as_ref().unwrap().to_str(), Some("build\\foo.obj"));
    assert_eq!(
        p.object_output_path().unwrap().to_str(),
        Some("build\\foo.obj")
    );
    assert_eq!(p.std.as_deref(), Some("c++20"));
    // /-spellings too
    let q = CcArgs::parse(&s(&["clang-cl", "-c", "/Fofoo.obj", "/std:c++17", "foo.c"])).unwrap();
    assert_eq!(q.output.as_ref().unwrap().to_str(), Some("foo.obj"));
    assert_eq!(q.std.as_deref(), Some("c++17"));
}

#[test]
fn parser_skips_gnu_only_rows_under_cl() {
    // -MT is a value-consuming gnu dep row. Under gcc the parser
    // consumes it AND its following token; under clang-cl the gnu row
    // is skipped (there -MT is single-token CRT selection), so the
    // next token is parsed independently rather than swallowed. The
    // value token carries a source extension so a broken skip is
    // observable: if -MT failed to consume it, it would surface as a
    // second source.
    let gnu = CcArgs::parse(&s(&["gcc", "-c", "-MT", "tgt.c", "a.c"])).unwrap();
    assert_eq!(gnu.sources.len(), 1, "-MT should consume tgt.c under gnu");
    assert_eq!(gnu.sources[0].to_str(), Some("a.c"));

    // Under clang-cl the gnu -MT row is skipped, so -MT does NOT
    // consume the following token; a.c is still the source. (If the
    // skip were broken, -MT would swallow a.c → sources empty.)
    let cl = CcArgs::parse(&s(&["clang-cl", "-c", "-MT", "a.c"])).unwrap();
    assert_eq!(cl.sources.len(), 1, "-MT must not consume a.c under cl");
    assert_eq!(cl.sources[0].to_str(), Some("a.c"));
}

#[test]
fn config_args_keeps_crt_flags_under_cl_strips_dep_under_gnu() {
    // Gnu: -MT is per-TU dep-target noise → stripped (with its value).
    let gnu = CcArgs::parse(&s(&["gcc", "-c", "-MT", "tgt", "-DFOO", "a.c"])).unwrap();
    assert!(!gnu.config_args().iter().any(|a| a == "-MT" || a == "tgt"));
    assert!(gnu.config_args().iter().any(|a| a == "-DFOO"));

    // Cl: -MT is CRT selection (CapturedByProbe) → MUST stay in the
    // probe-memo key, or a -MT compile reuses a -MD record (false hit).
    let cl = CcArgs::parse(&s(&["clang-cl", "-c", "-MT", "-DFOO", "a.c"])).unwrap();
    assert!(cl.config_args().iter().any(|a| a == "-MT"));

    // -MD — the spelling that motivated #285 — must likewise stay.
    let cl_md = CcArgs::parse(&s(&["clang-cl", "-c", "-MD", "-DFOO", "a.c"])).unwrap();
    assert!(cl_md.config_args().iter().any(|a| a == "-MD"));
}

#[test]
fn probe_args_strip_terminal_formatting_and_preserve_operands() {
    for driver in ["clang", "clang-cl"] {
        for flag in [
            "-fcolor-diagnostics",
            "-fno-color-diagnostics",
            "-fansi-escape-codes",
            "-fdiagnostics-color=always",
            "-fdiagnostics-format=msvc",
            "-fno-diagnostics-show-option",
        ] {
            let parsed = CcArgs::parse(&s(&[driver, "-c", flag, "a.c", "-O2"])).unwrap();
            assert_eq!(parsed.probe_args(), s(&["-c", "a.c", "-O2"]));
            assert_eq!(parsed.diagnostic_format_args(), s(&[flag]));
            assert_eq!(parsed.config_args(), s(&["-c", "-O2"]));
            assert!(parsed.rest.iter().any(|arg| arg == flag));
        }
    }
    let parsed = CcArgs::parse(&s(&[
        "clang",
        "-c",
        "-Xclang",
        "-fansi-escape-codes",
        "-Xclang",
        "-ffp-contract=off",
        "-I",
        "-fcolor-diagnostics",
        "-o",
        "-fansi-escape-codes",
        "a.c",
        "-Xclang",
    ]))
    .unwrap();
    assert_eq!(
        parsed.probe_args(),
        s(&[
            "-c",
            "-Xclang",
            "-ffp-contract=off",
            "-I",
            "-fcolor-diagnostics",
            "-o",
            "-fansi-escape-codes",
            "a.c",
            "-Xclang",
        ])
    );
}

#[cfg(unix)]
#[test]
fn terminal_formatting_shares_cc_keys_with_cold_and_warm_probes() {
    // The key reads the current directory and env through the prefix maps.
    let _lock = crate::test_support::process_state_test_lock();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let fake_cc =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_cc_diagnostics.sh");
    let compiler = CcCompiler::new();
    let file_hasher = crate::cache_key::FileHasher::new();
    let path_normalizer = crate::path_normalizer::PathNormalizer::empty();
    let parse = |flags: &[&str]| {
        let mut args = vec![
            fake_cc.to_string_lossy().into_owned(),
            "-c".into(),
            source.to_string_lossy().into_owned(),
        ];
        args.extend(flags.iter().map(|flag| flag.to_string()));
        compiler.parse(&args).unwrap()
    };
    let key = |flags: &[&str], cache: &Path| {
        compiler.key_for_test(
            &parse(flags),
            &KeyCtx {
                invocation_env: &crate::invocation::InvocationEnv::capture(),
                file_hasher: &file_hasher,
                path_normalizer: &path_normalizer,
                cache_dir: cache,
                key_salt: None,
                key_env_vars: &[],
                extra_inputs_digest: None,
                build_script_inputs_digest: None,
            },
        )
    };
    let warm = dir.path().join("warm");
    let baseline = key(&[], &warm);
    for (index, flag) in [
        "-fcolor-diagnostics",
        "-fno-color-diagnostics",
        "-fdiagnostics-color=always",
        "-fansi-escape-codes",
        "-fno-diagnostics-show-option",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            key(&[flag], &dir.path().join(format!("cold-{index}"))),
            baseline
        );
        assert_eq!(key(&[flag], &warm), baseline);
    }
    let msvc = key(&["-fdiagnostics-format=msvc"], &warm);
    assert_ne!(msvc, baseline, "an output format can print with nothing to report");
    assert_eq!(key(&["-fdiagnostics-format=msvc"], &dir.path().join("cold-msvc")), msvc);
    assert_ne!(key(&["-ffp-contract=off"], &warm), baseline);
}

/// Entries stored before the input race fixes can hold an object built from
/// other bytes than their key names, so no key of this release may be the
/// one those builds computed under artifact schema 2. Unix only: the key
/// runs the stand-in compiler, a shell script.
#[cfg(unix)]
#[test]
fn a_key_from_before_the_input_race_fixes_is_never_todays() {
    // The key reads the current directory and env through the prefix maps.
    let _lock = crate::test_support::process_state_test_lock();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let fake_cc =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_cc_diagnostics.sh");
    let compiler = CcCompiler::new();
    let file_hasher = crate::cache_key::FileHasher::new();
    let path_normalizer = crate::path_normalizer::PathNormalizer::empty();
    let parsed = compiler
        .parse(&[
            fake_cc.to_string_lossy().into_owned(),
            "-c".into(),
            source.to_string_lossy().into_owned(),
        ])
        .unwrap();
    let ctx = KeyCtx {
        invocation_env: &crate::invocation::InvocationEnv::capture(),
        file_hasher: &file_hasher,
        path_normalizer: &path_normalizer,
        cache_dir: &dir.path().join("cache"),
        key_salt: None,
        key_env_vars: &[],
        extra_inputs_digest: None,
        build_script_inputs_digest: None,
    };
    let key = |outcome: Result<CcKeyOutcome>| match outcome.unwrap() {
        CcKeyOutcome::Key(key) => key,
        CcKeyOutcome::Deferred(_) => panic!("an expansion key is never deferred"),
    };
    let today = key(compiler.cache_key_with(&parsed, &ctx, CcKeyDiscovery::Expansion));
    assert_eq!(
        today,
        key(compiler.cache_key_with(&parsed, &ctx, CcKeyDiscovery::Expansion))
    );
    for old_schema in [b"cc_artifact_schema:2\n", b"cc_artifact_schema:3\n"] {
        let before =
            key(compiler.cache_key_under(old_schema, &parsed, &ctx, CcKeyDiscovery::Expansion));
        assert_ne!(today, before);
    }
}

#[test]
fn terminal_formatting_shares_the_compile_first_read_set_memo() {
    let _lock = crate::test_support::process_state_test_lock();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let fake_cc =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_cc_diagnostics.sh");
    let memo = |flags: &[&str]| {
        let mut args = vec![
            fake_cc.to_string_lossy().into_owned(),
            "-c".into(),
            source.to_string_lossy().into_owned(),
        ];
        args.extend(flags.iter().map(|flag| flag.to_string()));
        let parsed = CcArgs::parse(&args).unwrap();
        cc_preprocess_memo_key(&parsed, &[], "fake clang 1.0").unwrap()
    };
    let baseline = memo(&[]);
    for flag in [
        "-fcolor-diagnostics",
        "-fno-color-diagnostics",
        "-fansi-escape-codes",
        "-fdiagnostics-color=always",
    ] {
        assert_eq!(memo(&[flag]), baseline);
    }
    assert_eq!(memo(&["-Xclang", "-fansi-escape-codes"]), baseline);
    assert_ne!(memo(&["-ffp-contract=off"]), baseline);
}

/// The probe-memo key must carry the separated `--param` VALUE.
///
/// `--param` is `CapturedByProbe` (#580), so its codegen effect is keyed
/// only through the resolved `cc -###` tokens — and the resolved record is
/// memoized per `config_args()`. The value rides in a bare token the flag
/// classifier calls inert, so if `config_args()` dropped it, two compiles
/// differing only in that value would share one probe record and collide
/// on a single key: a false hit under gcc, where the parameter really does
/// change codegen (`--param ssp-buffer-size=4` vs `=32` decides whether an
/// 8-byte buffer gets a stack canary).
///
/// It survives because it is neither a `drops_value` flag nor a source
/// file — `.h`/bare tokens are outside `SOURCE_EXTENSIONS`. Pin that, since
/// it is load-bearing for soundness and not obvious from the row itself.
#[test]
fn config_args_keeps_separated_param_value_issue_580() {
    let four = CcArgs::parse(&s(&["gcc", "-c", "--param", "ssp-buffer-size=4", "a.c"])).unwrap();
    let cfg = four.config_args();
    assert!(
        cfg.iter().any(|a| a == "--param"),
        "--param must stay in the probe-memo key: {cfg:?}"
    );
    assert!(
        cfg.iter().any(|a| a == "ssp-buffer-size=4"),
        "--param's value must stay in the probe-memo key: {cfg:?}"
    );

    // The whole point: a different value is a different memo key, so the
    // two compiles cannot share one resolved-invocation record.
    let thirty_two =
        CcArgs::parse(&s(&["gcc", "-c", "--param", "ssp-buffer-size=32", "a.c"])).unwrap();
    assert_ne!(
        cfg,
        thirty_two.config_args(),
        "differing --param values must not share a probe-memo key"
    );

    // Same for the forced-include header path, whose value token is inert
    // for the same reason (`.h` is not a source extension).
    let inc = CcArgs::parse(&s(&["gcc", "-c", "--include", "pfx.h", "a.c"])).unwrap();
    let inc_cfg = inc.config_args();
    assert!(
        inc_cfg.iter().any(|a| a == "--include") && inc_cfg.iter().any(|a| a == "pfx.h"),
        "--include and its header must stay in the probe-memo key: {inc_cfg:?}"
    );
    assert_eq!(
        inc.sources.len(),
        1,
        "the forced-include header must not be parsed as a second source: {:?}",
        inc.sources
    );
}

#[test]
fn config_args_strips_clang_cl_output() {
    let p = CcArgs::parse(&s(&["clang-cl", "-c", "-Fofoo.obj", "-guard:cf", "foo.c"])).unwrap();
    let cfg = p.config_args();
    assert!(
        !cfg.iter().any(|a| a.starts_with("-Fo")),
        "-Fo must be stripped from probe-memo key: {cfg:?}"
    );
    assert!(
        cfg.iter().any(|a| a == "-guard:cf"),
        "codegen flag must stay: {cfg:?}"
    );
}

#[test]
fn clang_cl_firefox_style_invocation_is_cacheable() {
    // The flags from issue #285's swgl log — non-debug subset.
    let p = CcArgs::parse(&s(&[
        "clang-cl",
        "-c",
        "foo.c",
        "-Fofoo.obj",
        "-fms-compatibility-version=19.50",
        "-guard:cf,nochecks",
        "-Gy",
        "-Gw",
        "-Oy",
        "-Zc:inline",
        "-MD",
    ]))
    .unwrap();
    let refuse = p.refuse_reasons(&[]);
    assert!(
        refuse.is_empty(),
        "should be cacheable, refused: {:?}",
        refuse.iter().map(|r| r.description()).collect::<Vec<_>>()
    );
    // As of #312, -Z7 is also cacheable (path inputs are folded into the key).
    let dbg = CcArgs::parse(&s(&["clang-cl", "-c", "foo.c", "-Fofoo.obj", "-Z7"])).unwrap();
    assert!(
        dbg.refuse_reasons(&[]).is_empty(),
        "-Z7 must be cacheable after #312, got: {:?}",
        dbg.refuse_reasons(&[])
            .iter()
            .map(|r| r.description())
            .collect::<Vec<_>>()
    );
    assert!(
        cl_debug_path_inputs(&dbg).is_some(),
        "-Z7 must activate the cl_debug_path_inputs key fold"
    );
}

// ── recognize ────────────────────────────────────────────────

#[test]
fn unresolved_bare_compilers_follow_each_clients_search_path() {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    let empty = root.path().join("empty");
    fs::create_dir(&bin).unwrap();
    fs::create_dir(&empty).unwrap();
    let program = "custom-client-compiler";
    let file = bin.join(program);
    kache_fs::testutil::write_executable(&file, "#!/bin/sh\nexit 0\n");
    let client = |path: &Path| {
        InvocationEnv::from_parts(
            [("PATH", path.as_os_str())],
            Some(root.path().to_owned()),
            None,
            root.path().to_owned(),
        )
    };
    let first = client(&bin);
    let second = client(&empty);
    assert!(!is_unresolvable_bare_program(program, &first));
    assert!(is_unresolvable_bare_program(program, &second));
    assert!(is_unresolvable_bare_program(
        "missing-client-compiler",
        &first
    ));
    for explicit in ["tools/compiler", r"tools\compiler", file.to_str().unwrap()] {
        assert!(!is_unresolvable_bare_program(explicit, &first));
        assert!(!is_unresolvable_bare_program(explicit, &second));
    }
    assert!(!is_unresolvable_bare_program(program, &first));
}

#[test]
fn recognizes_canonical_command_names() {
    for name in [
        "cc",
        "c++",
        "gcc",
        "g++",
        "clang",
        "clang++",
        "clang-cl",
        "zigcc",
        "/usr/bin/cc",
        "/usr/bin/gcc",
        "/usr/local/bin/clang++",
    ] {
        assert!(
            CcCompiler::recognizes(&s(&[name])),
            "should recognize {name}"
        );
    }
}

#[test]
fn recognizes_windows_exe_command_paths() {
    for name in [
        "clang.exe",
        "clang++.exe",
        "clang-cl.exe",
        "gcc.exe",
        "g++.exe",
        "C:/Users/dev/.mozbuild/clang/bin/clang.exe",
        r"C:\Users\dev\.mozbuild\clang\bin\clang.exe",
        "C:/Users/dev/.mozbuild/clang/bin/clang++.EXE",
    ] {
        assert!(
            CcCompiler::recognizes(&s(&[name])),
            "should recognize Windows compiler path {name}"
        );
    }
}

#[test]
fn adapter_descriptor_uses_cc_recognizer() {
    assert_eq!(ADAPTER.id(), CC_ID);
    assert!(ADAPTER.recognizes(&s(&["cc"])));
    assert!(!ADAPTER.recognizes(&s(&["rustc"])));
}

#[test]
fn recognizes_versioned_variants() {
    for name in [
        "gcc-13",
        "clang-15",
        "g++-12",
        "clang++-17",
        "gcc-13.exe",
        "clang++-17.exe",
    ] {
        assert!(
            CcCompiler::recognizes(&s(&[name])),
            "should recognize versioned {name}"
        );
    }
}

#[test]
fn recognizes_target_prefixed_cross_compilers() {
    for name in [
        "arm-linux-gnueabihf-gcc",
        "aarch64-linux-gnu-g++-13",
        "x86_64-w64-mingw32-clang",
        "riscv64-unknown-elf-clang++-18.1",
        "x86_64-w64-mingw32-clang-cl",
        "x86_64-w64-mingw32-gcc-posix",
        "x86_64-w64-mingw32-gcc-13-posix",
        "x86_64-w64-mingw32-g++-win32",
        "x86_64-w64-mingw32-c++-posix",
        "x86_64-w64-mingw32-cc-win32",
        "/opt/cross/bin/arm-none-eabi-gcc",
        r"C:\toolchains\bin\AARCH64-W64-MINGW32-GCC.EXE",
    ] {
        assert!(
            CcCompiler::recognizes(&s(&[name])),
            "should recognize target-prefixed compiler {name}"
        );
    }
}

#[test]
fn rejects_companion_tools_and_malformed_versions() {
    for name in [
        "gcc-ar",
        "gcc-nm",
        "gcc-ranlib",
        "arm-linux-gnueabihf-gcc-ar",
        "clang-format",
        "clang-tidy",
        "clangd",
        "ccache",
        "gcc-13..1",
        "clang-posix",
    ] {
        assert!(
            !CcCompiler::recognizes(&s(&[name])),
            "should NOT recognize companion tool {name}"
        );
    }
}

// Apple's /usr/bin/cc re-dispatches on argv[0] via xcode-select.
#[cfg(not(target_os = "macos"))]
#[test]
fn recognizes_unknown_wrapper_via_probe() {
    let _lock = crate::config::config_path_lock();
    let temp = tempfile::TempDir::new().unwrap();
    // Find a compiler on the system PATH to copy.
    let compilers = ["cc", "gcc", "clang"];
    let source_compiler = compilers.iter().find_map(|&c| {
        let path = crate::compiler::resolve_program_on_path(c)?;
        if crate::probe::probe_compiler_family(path.to_str()?).is_some() {
            Some(path)
        } else {
            None
        }
    });
    let Some(source_path) = source_compiler else {
        return; // Skip if no GCC/Clang C compiler is installed.
    };

    // Copy or symlink it to an unrecognized name in temp directory.
    let custom_name = "my-custom-compiler";
    let dest_path = temp.path().join(custom_name);

    std::os::unix::fs::symlink(&source_path, &dest_path).unwrap();

    // recognizes() should successfully probe and return true!
    let dest_str = dest_path.to_str().unwrap().to_string();
    assert!(CcCompiler::recognizes(std::slice::from_ref(&dest_str)));

    // The same wrapper must be detected when it is found by PATH. This
    // exercises the bare-name guard.
    let previous_path = std::env::var_os("PATH");
    let mut path_entries = vec![temp.path().to_path_buf()];
    if let Some(previous) = previous_path.as_deref() {
        path_entries.extend(std::env::split_paths(previous));
    }
    let joined_path = std::env::join_paths(path_entries).unwrap();
    unsafe {
        std::env::set_var("PATH", joined_path);
    }
    let recognized_by_bare_name = CcCompiler::recognizes(&s(&[custom_name]));
    unsafe {
        match previous_path {
            Some(previous) => std::env::set_var("PATH", previous),
            None => std::env::remove_var("PATH"),
        }
    }
    assert!(recognized_by_bare_name);

    // Must also succeed during actual wrapper dispatch when KACHE_ACTIVE is set in wrapper mode
    let recognized_during_dispatch = {
        let prev = std::env::var_os("KACHE_ACTIVE");
        unsafe {
            std::env::set_var("KACHE_ACTIVE", "1");
        }
        struct Guard(Option<std::ffi::OsString>);
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe {
                    match self.0.as_ref() {
                        Some(val) => std::env::set_var("KACHE_ACTIVE", val),
                        None => std::env::remove_var("KACHE_ACTIVE"),
                    }
                }
            }
        }
        let _guard = Guard(prev);
        CcCompiler::recognizes(std::slice::from_ref(&dest_str))
    };
    assert!(
        recognized_during_dispatch,
        "unknown compiler wrapper must be recognized during wrapper dispatch when KACHE_ACTIVE is set"
    );
}

#[test]
fn recognizes_does_not_probe_kache_subcommands() {
    assert!(!CcCompiler::recognizes(&s(&["list"])));
    assert!(!CcCompiler::recognizes(&s(&["gc"])));
    assert!(!CcCompiler::recognizes(&s(&["monitor"])));
    assert!(!CcCompiler::recognizes(&s(&["config"])));
}

#[test]
fn recognizes_checks_path_separators_and_path_resolution() {
    // Bare name not on PATH -> returns false without probing
    assert!(!CcCompiler::recognizes(&s(&[
        "kache_nonexistent_cc_binary_12345"
    ])));

    // Path with separators that does not exist -> returns false
    let nonexistent_path = "/nonexistent/path/to/mycc";
    assert!(!CcCompiler::recognizes(&s(&[nonexistent_path])));
}

#[test]
fn recognizes_family_probe_matches_dash_e_with_file_arg() {
    assert!(CcCompiler::recognizes_family_probe(&s(&[
        "-E",
        "/tmp/probe.c"
    ])));
    assert!(CcCompiler::recognizes_family_probe(&s(&[
        "-E",
        "/tmp/detect_compiler_family.c"
    ])));
}

#[test]
fn recognizes_family_probe_rejects_dash_e_alone() {
    assert!(!CcCompiler::recognizes_family_probe(&s(&["-E"])));
}

#[test]
fn recognizes_family_probe_rejects_non_probe_shapes() {
    for argv in [
        vec![],
        s(&["-c", "foo.c"]),
        s(&["--version"]),
        s(&["-dumpmachine"]),
        s(&["report"]),
        s(&["foo.c"]),
    ] {
        assert!(
            !CcCompiler::recognizes_family_probe(&argv),
            "should NOT recognize {argv:?} as cc-probe"
        );
    }
}

// ── family-probe compiler recovery (issue #286) ──────────────

fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn probe_compiler_recovers_real_compiler_from_target_cc_var() {
    // The exact shape from issue #286: mozbuild sets the
    // target-prefixed CC var to `kache <clang-cl>`, the cc crate
    // drops clang-cl from the family probe, and kache must recover
    // it from the environment.
    let vars = env(&[(
        "CC_aarch64_pc_windows_msvc",
        "C:/Users/sasch/.cargo/bin/kache.exe C:/Users/sasch/.mozbuild/clang/bin/clang-cl.exe",
    )]);
    assert_eq!(
        resolve_probe_compiler("kache", None, vars),
        Some("C:/Users/sasch/.mozbuild/clang/bin/clang-cl.exe".to_string())
    );
}

#[test]
fn probe_compiler_recovers_from_plain_cc() {
    assert_eq!(
        resolve_probe_compiler("kache", None, env(&[("CC", "kache cc")])),
        Some("cc".to_string())
    );
}

#[test]
fn probe_compiler_recovers_from_cxx_when_no_cc() {
    assert_eq!(
        resolve_probe_compiler("kache", None, env(&[("CXX", "kache clang++")])),
        Some("clang++".to_string())
    );
}

#[test]
fn probe_compiler_prefers_cc_over_cxx() {
    // Both wrap kache; the C variable wins (the probe file is C).
    let vars = env(&[("CXX", "kache clang++"), ("CC", "kache clang")]);
    assert_eq!(
        resolve_probe_compiler("kache", None, vars),
        Some("clang".to_string())
    );
}

#[test]
fn probe_compiler_matches_self_stem_case_insensitively() {
    // Windows path with an upper-case .EXE and mixed-case stem.
    let vars = env(&[("CC", r"C:\bin\KACHE.EXE clang-cl.exe")]);
    assert_eq!(
        resolve_probe_compiler("kache", None, vars),
        Some("clang-cl.exe".to_string())
    );
}

#[test]
fn probe_compiler_none_when_cc_is_not_kache_wrapped() {
    // A plain compiler (no kache wrapper) is not ours to recover.
    assert_eq!(
        resolve_probe_compiler("kache", None, env(&[("CC", "clang -fPIC")])),
        None
    );
}

#[test]
fn probe_compiler_none_when_only_self_present() {
    // `CC=kache` with no trailing compiler (and the RUSTC_WRAPPER
    // shape) leaves nothing to forward to.
    assert_eq!(
        resolve_probe_compiler("kache", None, env(&[("CC", "kache")])),
        None
    );
    assert_eq!(
        resolve_probe_compiler("kache", None, env(&[("CC", "kache kache")])),
        None
    );
}

#[test]
fn probe_compiler_ignores_non_compiler_env_vars() {
    // Flags and ccache-style vars must never be mistaken for a
    // `<wrapper> <compiler>` pair even if they mention kache.
    let vars = env(&[
        ("CFLAGS", "kache -O2"),
        ("CXXFLAGS", "kache -O2"),
        ("CCACHE_DIR", "kache whatever"),
        ("RUSTC_WRAPPER", "kache"),
    ]);
    assert_eq!(resolve_probe_compiler("kache", None, vars), None);
}

#[test]
fn probe_compiler_prefers_target_specific_cc_var() {
    // mozbuild sets both a host and a target compiler. With TARGET
    // known, kache must pick the target-specific var the cc crate
    // actually read — not whichever the environment lists first.
    let vars = env(&[
        ("HOST_CC", "kache gcc"),
        ("CC_aarch64_pc_windows_msvc", "kache clang-cl.exe"),
    ]);
    assert_eq!(
        resolve_probe_compiler("kache", Some("aarch64-pc-windows-msvc"), vars),
        Some("clang-cl.exe".to_string())
    );
}

#[test]
fn probe_compiler_matches_dashed_target_cc_var() {
    // The cc crate also reads the un-underscored `CC_<triple>` form.
    let vars = env(&[("CC_aarch64-pc-windows-msvc", "kache clang-cl.exe")]);
    assert_eq!(
        resolve_probe_compiler("kache", Some("aarch64-pc-windows-msvc"), vars),
        Some("clang-cl.exe".to_string())
    );
}

#[test]
fn probe_compiler_target_specific_beats_bare_cc() {
    let vars = env(&[
        ("CC", "kache gcc"),
        ("CC_x86_64_unknown_linux_gnu", "kache clang"),
    ]);
    assert_eq!(
        resolve_probe_compiler("kache", Some("x86_64-unknown-linux-gnu"), vars),
        Some("clang".to_string())
    );
}

#[test]
fn probe_compiler_deterministic_when_target_unknown() {
    // Two target-suffixed vars and no TARGET to disambiguate: the pick
    // must be stable across environment iteration order, not flaky.
    let a = env(&[("CC_zzz", "kache zzz-cc"), ("CC_aaa", "kache aaa-cc")]);
    let b = env(&[("CC_aaa", "kache aaa-cc"), ("CC_zzz", "kache zzz-cc")]);
    assert_eq!(
        resolve_probe_compiler("kache", None, a),
        Some("aaa-cc".to_string())
    );
    assert_eq!(
        resolve_probe_compiler("kache", None, b),
        Some("aaa-cc".to_string())
    );
}

#[test]
fn recognizes_rejects_non_c_compilers() {
    for name in [
        "rustc",
        "ld",
        "ar",
        "make",
        "cmake",
        "ccache",
        "--crate-name",
    ] {
        assert!(
            !CcCompiler::recognizes(&s(&[name])),
            "should NOT recognize {name}"
        );
    }
    assert!(!CcCompiler::recognizes(&[]));
}

// ── parser: program / rest ──────────────────────────────────

#[test]
fn parse_splits_program_from_rest() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o"])).unwrap();
    assert_eq!(parsed.program, "cc");
    assert_eq!(parsed.rest, vec!["-c", "foo.c", "-o", "foo.o"]);
}

// ── parser: compile mode ────────────────────────────────────

#[test]
fn parse_default_mode_is_link() {
    // No `-c`, `-E`, `-S` → default cargo / cc-crate "compile + link" shape.
    let parsed = CcArgs::parse(&s(&["cc", "foo.c", "-o", "foo"])).unwrap();
    assert_eq!(parsed.mode, CompileMode::Link);
}

#[test]
fn parse_dash_c_sets_compile_mode() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o"])).unwrap();
    assert_eq!(parsed.mode, CompileMode::Compile);
}

#[test]
fn parse_slash_c_sets_compile_mode_for_cl_only() {
    // clang-cl accepts the MSVC `/c` spelling; kache must treat it as a
    // compile (not default link mode → passthrough). Box-confirmed gap.
    let cl = CcArgs::parse(&s(&["clang-cl", "/c", "a.c", "-Foa.obj"])).unwrap();
    assert_eq!(cl.mode, CompileMode::Compile, "cl `/c` must set Compile");

    // Dash `-c` still works for cl.
    let cl_dash = CcArgs::parse(&s(&["clang-cl", "-c", "a.c"])).unwrap();
    assert_eq!(cl_dash.mode, CompileMode::Compile);

    // gnu must NOT treat `/c` as a compile marker (it's a path there).
    let gnu = CcArgs::parse(&s(&["gcc", "/c", "a.c"])).unwrap();
    assert_ne!(gnu.mode, CompileMode::Compile, "gnu `/c` is not a flag");
}

#[test]
fn parse_dash_e_sets_preprocess_mode() {
    let parsed = CcArgs::parse(&s(&["cc", "-E", "foo.c"])).unwrap();
    assert_eq!(parsed.mode, CompileMode::Preprocess);
}

#[test]
fn parse_dash_s_sets_assemble_mode() {
    let parsed = CcArgs::parse(&s(&["cc", "-S", "foo.c"])).unwrap();
    assert_eq!(parsed.mode, CompileMode::Assemble);
}

// ── parser: output ──────────────────────────────────────────

#[test]
fn parse_dash_o_sets_output() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "build/foo.o"])).unwrap();
    assert_eq!(parsed.output, Some(PathBuf::from("build/foo.o")));
}

#[test]
fn parse_no_output_means_compiler_default() {
    // Without `-o`, the compiler picks (e.g., `a.out` for link mode).
    let parsed = CcArgs::parse(&s(&["cc", "foo.c"])).unwrap();
    assert_eq!(parsed.output, None);
}

// ── parser: sources ─────────────────────────────────────────

#[test]
fn parse_collects_source_files_by_extension() {
    let parsed = CcArgs::parse(&s(&["cc", "main.c", "util.c", "-o", "foo", "lib.cpp"])).unwrap();
    assert_eq!(
        parsed.sources,
        vec![
            PathBuf::from("main.c"),
            PathBuf::from("util.c"),
            PathBuf::from("lib.cpp"),
        ]
    );
}

#[test]
fn parse_recognizes_objc_and_assembly_extensions() {
    // Coverage of the long extension list — pin all the obscure
    // ones so a future ergonomic cleanup of SOURCE_EXTENSIONS
    // (e.g. removing the `.M` Objective-C uppercase variant)
    // doesn't silently break parsing.
    for src in &[
        "foo.m", "foo.mm", "foo.M", // Objective-C / C++
        "foo.i", "foo.ii", // pre-preprocessed
        "foo.s", "foo.S", "foo.sx", // assembly
    ] {
        let parsed = CcArgs::parse(&s(&["cc", "-c", src])).unwrap();
        assert_eq!(
            parsed.sources,
            vec![PathBuf::from(src)],
            "expected {src} to be recognized as a source"
        );
    }
}

#[test]
fn parse_ignores_non_source_positional_args() {
    // Positional args without a recognized source extension stay
    // in `rest` (so they're passed through verbatim) but don't
    // count as sources.
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-lpthread"])).unwrap();
    assert_eq!(parsed.sources, vec![PathBuf::from("foo.c")]);
    // Library link flags etc. live in `rest` for re-execution.
    assert!(parsed.rest.contains(&"-lpthread".to_string()));
}

// ── parser: includes ────────────────────────────────────────

#[test]
fn parse_includes_separate_arg_form() {
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        "foo.c",
        "-I",
        "include",
        "-I",
        "/usr/local/include",
    ]))
    .unwrap();
    assert_eq!(
        parsed.includes,
        vec![
            PathBuf::from("include"),
            PathBuf::from("/usr/local/include"),
        ]
    );
}

#[test]
fn parse_includes_sticky_form() {
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        "foo.c",
        "-Iinclude",
        "-I/usr/local/include",
    ]))
    .unwrap();
    assert_eq!(
        parsed.includes,
        vec![
            PathBuf::from("include"),
            PathBuf::from("/usr/local/include"),
        ]
    );
}

// ── parser: defines ─────────────────────────────────────────

#[test]
fn parse_defines_with_and_without_values() {
    let parsed = CcArgs::parse(&s(&[
        "cc", "-c", "foo.c", "-DFOO", "-DBAR=42", "-D", "BAZ=qux",
    ]))
    .unwrap();
    assert_eq!(
        parsed.defines,
        vec![
            ("FOO".to_string(), None),
            ("BAR".to_string(), Some("42".to_string())),
            ("BAZ".to_string(), Some("qux".to_string())),
        ]
    );
}

// ── parser: optimization / debug / std / pic ────────────────

#[test]
fn parse_optimization_levels() {
    for (flag, expected) in [
        ("-O0", OptLevel::O0),
        ("-O1", OptLevel::O1),
        ("-O", OptLevel::O1), // bare -O = -O1
        ("-O2", OptLevel::O2),
        ("-O3", OptLevel::O3),
        ("-Os", OptLevel::Os),
        ("-Oz", OptLevel::Oz),
        ("-Og", OptLevel::Og),
    ] {
        let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", flag])).unwrap();
        assert_eq!(parsed.optimization, Some(expected), "for {flag}");
    }
}

#[test]
fn parse_debug_levels() {
    for (flag, expected) in [
        ("-g", 2u8), // bare -g = compiler default (2)
        ("-g0", 0),
        ("-g1", 1),
        ("-g2", 2),
        ("-g3", 3),
    ] {
        let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", flag])).unwrap();
        assert_eq!(parsed.debug_level, Some(expected), "for {flag}");
    }
}

#[test]
fn parse_std_strips_prefix() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-std=c++17"])).unwrap();
    assert_eq!(parsed.std, Some("c++17".to_string()));
}

#[test]
fn node_language_standard_is_keyed() {
    let args = ["cc", "-c", "foo.c", "-o", "foo.o", "--std=gnu11"];
    let parsed = CcArgs::parse(&s(&args)).unwrap();
    assert_eq!(parsed.std.as_deref(), Some("gnu11"));
    assert!(refuse_descriptions(&args).is_empty());
}

#[test]
fn parse_pic_flags() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-fPIC"])).unwrap();
    assert!(parsed.pic);
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-fpic"])).unwrap();
    assert!(parsed.pic);
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c"])).unwrap();
    assert!(!parsed.pic);
}

// ── parser: depinfo ─────────────────────────────────────────

#[test]
fn parse_depinfo_mmd_excludes_system_headers() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-MMD"])).unwrap();
    let d = parsed.depinfo.expect("dep-info should be set");
    assert!(d.emit);
    assert!(!d.include_system);
    assert_eq!(d.output, None);
    assert!(d.targets.is_empty());
}

#[test]
fn parse_depinfo_md_includes_system_headers() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-MD"])).unwrap();
    let d = parsed.depinfo.expect("dep-info should be set");
    assert!(d.emit);
    assert!(d.include_system);
}

#[test]
fn parse_depinfo_mf_sets_output_path() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-MMD", "-MF", "build/foo.d"])).unwrap();
    let d = parsed.depinfo.expect("dep-info should be set");
    assert_eq!(d.output, Some(PathBuf::from("build/foo.d")));
}

#[test]
fn parse_depinfo_targets_keep_every_mt_and_mq_in_order() {
    let parsed = CcArgs::parse(&s(&[
        "cc", "-c", "foo.c", "-MMD", "-MT", "build/foo.o", "-MQ", "a$b", "-MT", "c",
    ]))
    .unwrap();
    let d = parsed.depinfo.expect("dep-info should be set");
    assert_eq!(
        d.targets,
        vec![
            ("build/foo.o".to_string(), false),
            ("a$b".to_string(), true),
            ("c".to_string(), false),
        ]
    );
}

#[test]
fn depinfo_object_target_is_the_output_when_it_is_the_only_plain_target() {
    let target = |args: &[&str]| cc_depinfo_object_target(&CcArgs::parse(&s(args)).unwrap());
    assert_eq!(
        target(&["cc", "-MD", "-c", "x.c", "-o", "a/x.o"]).as_deref(),
        Some("a/x.o")
    );
    assert_eq!(target(&["cc", "-MD", "-c", "src/x.c"]).as_deref(), Some("x.o"));
    assert_eq!(
        target(&["cc", "-MD", "-c", "x.c", "-o", "CMakeFiles/cmTC_1a.dir/x.c.o"]).as_deref(),
        Some("CMakeFiles/cmTC_1a.dir/x.c.o")
    );
    assert_eq!(
        target(&["cc", "-MD", "-MT", "a/x.o", "-c", "x.c", "-o", "a/x.o"]).as_deref(),
        Some("a/x.o")
    );
    assert_eq!(target(&["cc", "-c", "x.c", "-o", "a/x.o"]), None, "no dep-info");
    assert_eq!(
        target(&["cc", "-MD", "-MT", "other", "-c", "x.c", "-o", "a/x.o"]),
        None,
        "another target"
    );
    assert_eq!(
        target(&["cc", "-MD", "-MT", "a/x.o", "-MT", "b", "-c", "x.c", "-o", "a/x.o"]),
        None,
        "a second target"
    );
    assert_eq!(
        target(&["cc", "-MD", "-c", "x.c", "-o", "a b/x.o"]),
        None,
        "Make quotes a space"
    );
    assert_eq!(target(&["cc", "-MD", "-c", "x.c", "-o", "a$/x.o"]), None, "and a dollar");
}

#[test]
fn parse_depinfo_mp_and_mg_shape_flags() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-MMD", "-MP", "-MG"])).unwrap();
    let d = parsed.depinfo.expect("dep-info should be set");
    assert!(d.phony_targets);
    assert!(d.missing_generated);
}

#[test]
fn parse_no_depinfo_flags_means_no_depinfo_struct() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o"])).unwrap();
    assert!(parsed.depinfo.is_none());
}

#[test]
fn depinfo_path_modifiers_alone_do_not_emit_depinfo() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-MF", "deps/foo.d"])).unwrap();
    assert!(parsed.depinfo.is_some());
    assert_eq!(parsed.depinfo_output_path(), None);
    assert_eq!(parsed.depinfo_anchor(), None);
}

// ── parser: language override ───────────────────────────────

#[test]
fn parse_language_override() {
    let parsed = CcArgs::parse(&s(&["cc", "-x", "c++", "-c", "src"])).unwrap();
    assert_eq!(parsed.language_override, Some("c++".to_string()));
}

#[test]
fn parse_language_override_sticky_form() {
    for (flag, expected) in [
        ("-xc", "c"),
        ("-xc++", "c++"),
        ("-xobjective-c", "objective-c"),
        ("-xobjective-c++", "objective-c++"),
    ] {
        let parsed = CcArgs::parse(&s(&["cc", flag, "-c", "foo.c"])).unwrap();
        assert_eq!(
            parsed.language_override,
            Some(expected.to_string()),
            "for {flag}"
        );
    }
}

#[test]
fn parse_table_driven_value_forms() {
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        "foo.c",
        "-I",
        "include",
        "-Ivendor",
        "-D",
        "FOO=1",
        "-DBAR",
        "-std=c++20",
        "-xobjective-c++",
        "-o",
        "foo.o",
    ]))
    .unwrap();

    assert_eq!(
        parsed.includes,
        vec![PathBuf::from("include"), PathBuf::from("vendor")]
    );
    assert_eq!(
        parsed.defines,
        vec![
            ("FOO".to_string(), Some("1".to_string())),
            ("BAR".to_string(), None),
        ]
    );
    assert_eq!(parsed.std, Some("c++20".to_string()));
    assert_eq!(parsed.language_override, Some("objective-c++".to_string()));
    assert_eq!(parsed.output, Some(PathBuf::from("foo.o")));
}

// ── classifier table validation ─────────────────────────────

/// Every `Matcher::Regex` row in [`CC_FLAGS`] must compile as a
/// valid anchored regex. CI safety: production lookups assume
/// pre-validated patterns; a typo in a row should fail here, not
/// at first use on a developer's machine.
#[test]
fn cc_flags_table_regexes_compile() {
    crate::compiler::flags::assert_table_regexes_compile(CC_FLAGS);
}

// ── refuse-to-cache: per-case ───────────────────────────────

fn refuse_descriptions(args: &[&str]) -> Vec<&'static str> {
    refuse_descriptions_with_flags(args, &[])
}

fn refuse_descriptions_with_flags(args: &[&str], extra: &[String]) -> Vec<&'static str> {
    let parsed = CcArgs::parse(&s(args)).unwrap();
    parsed
        .refuse_reasons(extra)
        .iter()
        .map(|r| r.description())
        .collect()
}

#[test]
fn refuses_cuda_language_override_in_both_forms() {
    for args in [
        vec!["cc", "-x", "cuda", "-c", "foo.cpp"],
        vec!["cc", "-xcuda", "-c", "foo.cpp"],
    ] {
        let descs = refuse_descriptions(&args);
        assert!(
            descs.iter().any(|d| d.contains("language override")),
            "CUDA language override must refuse, got: {descs:?}"
        );
    }
}

#[test]
fn accepts_all_allowlisted_language_overrides() {
    for language in LANGUAGE_OVERRIDE_ALLOWLIST.iter().filter(|language| !language.ends_with("-header")) {
        let descs = refuse_descriptions(&["cc", "-x", language, "-c", "foo.cpp"]);
        assert!(
            descs.is_empty(),
            "allowlisted language {language} should remain cacheable, got: {descs:?}"
        );
    }
}

#[test]
fn refuses_cuda_source_with_dedicated_reason() {
    let descs = refuse_descriptions(&["cc", "-c", "foo.cu"]);
    assert!(
        descs.iter().any(|d| d.contains("CUDA source input")),
        "CUDA source must get its dedicated refusal, got: {descs:?}"
    );
    assert!(
        !descs.iter().any(|d| d.contains("no source file")),
        "CUDA source must not be misreported as missing, got: {descs:?}"
    );
}

#[test]
fn refuses_response_files() {
    let descs = refuse_descriptions(&["cc", "-c", "@flags.rsp"]);
    assert!(
        descs.iter().any(|d| d.contains("response file")),
        "expected response-file refuse, got: {descs:?}"
    );
}

#[test]
fn cl_slash_flag_refuses_but_gnu_treats_it_positional() {
    // Layer 0's most operator-visible invariant, end to end: under
    // clang-cl an unmodeled `/`-flag fails closed (refuse →
    // passthrough); under gcc the same token is an inert positional,
    // so it does not produce an unsupported-flag refusal.
    //
    // Note: `/O2` was previously the unmodeled example but Layer 2
    // now classifies it as CapturedByProbe. Use `/unknown` (genuinely
    // unmodeled) to keep testing the invariant that an unclassified
    // slash flag refuses under Cl but not under Gnu.
    let cl = refuse_descriptions(&["clang-cl", "-c", "/unknown", "a.c"]);
    assert!(
        cl.iter().any(|d| d.contains("unsupported flag")),
        "clang-cl /unknown should refuse as an unsupported flag, got: {cl:?}"
    );
    let gnu = refuse_descriptions(&["gcc", "-c", "/unknown", "a.c"]);
    assert!(
        !gnu.iter().any(|d| d.contains("unsupported flag")),
        "gcc /unknown is an inert positional, not an unsupported flag, got: {gnu:?}"
    );
    // But /O2 itself is now modeled (CapturedByProbe) and must not refuse.
    let cl_o2 = refuse_descriptions(&["clang-cl", "-c", "/O2", "a.c"]);
    assert!(
        !cl_o2.iter().any(|d| d.contains("unsupported flag")),
        "clang-cl /O2 is now CapturedByProbe (Layer 2) and must not refuse, got: {cl_o2:?}"
    );
}

#[test]
fn clang_cl_debug_is_now_cacheable_and_path_keyed() {
    // As of #312 the old "clang-cl debug" refusal is gone. The `-g`
    // form and the native MSVC `/Z7`/`-Z7`/`/Zi` spellings must all
    // cache (empty refuse_reasons) and must be recognised as a debug
    // compile that folds path inputs into the key.
    for flag in ["-g2", "/Z7", "-Z7", "/Zi", "/ZI", "/Zd"] {
        let p = CcArgs::parse(&s(&["clang-cl", "-c", "a.c", "-Foa.obj", flag])).unwrap();
        let descs = p
            .refuse_reasons(&[])
            .iter()
            .map(|r| r.description())
            .collect::<Vec<_>>();
        assert!(
            descs.is_empty(),
            "{flag} must be cacheable now, got: {descs:?}"
        );
        // cl_debug_path_inputs must return Some(…) so the key fold fires.
        assert!(
            cl_debug_path_inputs(&p).is_some(),
            "{flag}: cl_debug_path_inputs must recognise a debug compile"
        );
        assert!(
            p.embeds_codeview_debug(),
            "{flag}: clang-cl debug objects stay machine-local"
        );
    }
    // gcc debug never goes through the cl path-fold path.
    let gnu = CcArgs::parse(&s(&["gcc", "-c", "a.c", "-g2"])).unwrap();
    assert!(
        !gnu.embeds_codeview_debug(),
        "GCC debug objects may publish to a remote"
    );
    assert_eq!(
        cl_debug_path_inputs(&gnu),
        None,
        "gnu debug must not fold cl paths"
    );
}

#[test]
fn clang_cl_debug_compiles_are_no_longer_refused() {
    for f in ["/Z7", "/Zi", "/ZI", "-Z7"] {
        let p = CcArgs::parse(&s(&["clang-cl", "-c", "a.c", "-Foa.obj", f])).unwrap();
        let reasons = p.refuse_reasons(&[]);
        assert!(
            reasons.is_empty(),
            "{f}: clang-cl debug must be cacheable now, got: {reasons:?}"
        );
    }
    // -g form too.
    let g = CcArgs::parse(&s(&["clang-cl", "-c", "a.c", "-Foa.obj", "-g"])).unwrap();
    assert!(
        g.refuse_reasons(&[]).is_empty(),
        "-g clang-cl must be cacheable"
    );
}

#[test]
fn clang_cl_slash_c_compile_is_not_refused() {
    // `/c` must be cacheable end-to-end: the parser sets compile mode AND
    // the unsupported-flag classifier must accept it (ParserHandled).
    // Regression for the box-found gap where `/c` hit "unsupported flag(s): /c".
    let p = CcArgs::parse(&s(&["clang-cl", "/c", "a.c", "-Foa.obj"])).unwrap();
    assert_eq!(p.mode, CompileMode::Compile);
    assert!(
        p.refuse_reasons(&[]).is_empty(),
        "clang-cl /c must not be refused, got: {:?}",
        p.refuse_reasons(&[])
    );
    // And the debug form stays cacheable too.
    let d = CcArgs::parse(&s(&["clang-cl", "/c", "a.c", "-Foa.obj", "/Z7"])).unwrap();
    assert!(
        d.refuse_reasons(&[]).is_empty(),
        "clang-cl /c /Z7 must not be refused"
    );
}

#[test]
fn universal_objects_cache_as_plain_compiles_only() {
    let single = refuse_descriptions(&["clang", "-c", "foo.c", "-arch", "arm64"]);
    assert!(single.is_empty(), "{single:?}");
    let multi = refuse_descriptions(&["clang", "-c", "foo.c", "-arch", "arm64", "-arch", "x86_64"]);
    assert!(multi.is_empty(), "{multi:?}");
    for extra in [&["--coverage"][..], &["-g", "-gsplit-dwarf"], &["--serialize-diagnostics", "u.dia"]] {
        let args: Vec<&str> = ["clang", "-c", "foo.c", "-o", "foo.o", "-arch", "arm64", "-arch", "x86_64"]
            .iter()
            .chain(extra)
            .copied()
            .collect();
        let descs = refuse_descriptions(&args);
        assert!(descs.iter().any(|d| d.contains("multi-arch")), "{extra:?}: {descs:?}");
    }
}

#[test]
fn universal_slices_are_keyed_one_arch_at_a_time() {
    let parsed = CcArgs::parse(&s(&[
        "clang", "-arch", "arm64", "-O2", "-arch", "x86_64", "-arch", "arm64", "-c", "u.c",
    ]))
    .unwrap();
    assert!(parsed.is_universal());
    assert_eq!(parsed.arch_slices(), s(&["arm64", "x86_64"]));
    assert_eq!(parsed.single_slice("x86_64").unwrap().rest, s(&["-arch", "x86_64", "-O2", "-c", "u.c"]));
    assert!(!parsed.single_slice("x86_64").unwrap().is_universal());
    assert_eq!(cc_target_arch(&parsed), "arm64+x86_64");

    let xarch = CcArgs::parse(&s(&[
        "clang", "-arch", "arm64", "-arch", "x86_64", "-Xarch_arm64", "-DSLICE=1", "-c", "u.c",
    ]))
    .unwrap();
    assert!(xarch.refuse_reasons(&[]).is_empty(), "{:?}", xarch.refuse_reasons(&[]));
    let arm = xarch.single_slice("arm64").unwrap();
    assert_eq!(arm.rest, s(&["-arch", "arm64", "-DSLICE=1", "-c", "u.c"]));
    assert_eq!(arm.defines, [("SLICE".to_string(), Some("1".to_string()))]);
    let intel = xarch.single_slice("x86_64").unwrap();
    assert_eq!(intel.rest, s(&["-arch", "x86_64", "-c", "u.c"]));
    assert!(intel.defines.is_empty());
    let other = CcArgs::parse(&s(&[
        "clang", "-arch", "arm64", "-arch", "x86_64", "-Xarch_x86_64", "-DSLICE=1", "-c", "u.c",
    ]))
    .unwrap();
    assert_ne!(cc_raw_flags_for_key(&xarch, &[]), cc_raw_flags_for_key(&other, &[]));
    for refused in [
        &["clang", "-arch", "arm64", "-Xarch_arm64", "-DSLICE=1", "-c", "u.c"][..],
        &["clang", "-arch", "arm64", "-arch", "x86_64", "-Xarch_i386", "-DSLICE=1", "-c", "u.c"],
        &["clang", "-arch", "arm64", "-arch", "x86_64", "-c", "u.c", "-Xarch_arm64"],
        &["clang", "-arch", "arm64", "-arch", "x86_64", "-Xarch_arm64", "-Xarch_x86_64", "-DS", "-c", "u.c"],
        &["clang", "-arch", "arm64", "-arch", "x86_64", "-Xarch_arm64", "-arch", "-c", "u.c"],
    ] {
        let parsed = CcArgs::parse(&s(refused)).unwrap();
        assert!(
            parsed.refuse_reasons(&[]).iter().any(|r| r.description().contains("-Xarch_")),
            "{refused:?}: {:?}",
            parsed.refuse_reasons(&[])
        );
    }
    assert!(!cc_direct_key_eligible(&parsed), "the compiler's depfile lists one slice");
    let plain = CcArgs::parse(&s(&["clang", "-arch", "arm64", "-c", "u.c"])).unwrap();
    assert!(!plain.is_universal());
    assert_eq!(cc_target_arch(&plain), "arm64");
}

#[test]
fn diagnostics_replay_only_under_the_color_setting_they_were_printed_with() {
    let fingerprint = |args: &[&str]| {
        CcArgs::parse(&s(&[&["clang", "-c", "u.c"][..], args].concat()))
            .unwrap()
            .diagnostic_format_fingerprint()
    };
    let plain = fingerprint(&[]);
    let color = fingerprint(&["-fdiagnostics-color=always"]);
    assert!(diagnostic_replay(&color, &color));
    assert!(!diagnostic_replay(&color, &plain), "stripping escapes would strip the source's own");
    assert!(!diagnostic_replay(&plain, &color), "plain text cannot be colored");
    for off in [
        &["-fno-color-diagnostics"][..],
        &["-fdiagnostics-color=never"],
        &["-fdiagnostics-color=auto"],
        &["-fcolor-diagnostics", "-fno-color-diagnostics"],
    ] {
        assert!(!diagnostic_replay(&color, &fingerprint(off)), "{off:?}");
        assert!(diagnostic_replay(&plain, &fingerprint(off)), "{off:?}");
    }
    for on in [&["-fcolor-diagnostics"][..], &["-Xclang", "-fcolor-diagnostics"], &["-fno-color-diagnostics", "-fdiagnostics-color"]] {
        assert!(diagnostic_replay(&color, &fingerprint(on)), "{on:?}");
    }
    let no_option = fingerprint(&["-fno-diagnostics-show-option"]);
    assert!(!diagnostic_replay(&plain, &no_option), "other formatting still has to agree");
}

#[test]
fn diagnostics_written_to_files_refuse() {
    for args in [
        &["gcc", "-c", "u.c", "-o", "u.o", "-fdiagnostics-format=sarif-file"][..],
        &["gcc", "-c", "u.c", "-o", "u.o", "-fdiagnostics-add-output=sarif"],
        &["gcc", "-c", "u.c", "-o", "u.o", "-fdiagnostics-set-output=sarif:file=u.sarif"],
        &["clang", "-c", "u.c", "-o", "u.o", "-fdiagnostics-format=json-file"],
        &["gcc", "-S", "u.c", "-o", "u.s", "-fdiagnostics-format=json-file"],
        &["gcc", "-c", "u.c", "-fdiagnostics-format=json-file", "-fdiagnostics-format=text"],
    ] {
        let descs = refuse_descriptions(args);
        assert!(descs.iter().any(|d| d.contains("written to a file")), "{args:?}: {descs:?}");
    }
    let json = |args: &[&str]| {
        let parsed = CcArgs::parse(&s(args)).unwrap();
        assert!(parsed.refuse_reasons(&[]).is_empty(), "{args:?}");
        parsed
            .sidecar_outputs()
            .into_iter()
            .filter(|out| out.role == CcSidecar::JsonDiagnostics && out.presence == CcSidecarPresence::Required)
            .map(|out| out.path)
            .collect::<Vec<_>>()
    };
    let format = "-fdiagnostics-format=json-file";
    assert_eq!(json(&["gcc", "-c", "src/w.c", format]), [PathBuf::from("w.c.gcc.json")]);
    assert_eq!(json(&["gcc", "-c", "src/w.c", "-o", "out/a.b.o", format]), [PathBuf::from("a.b.c.gcc.json")]);
    assert_eq!(json(&["g++", "-c", "w.cpp", "-o", "out/noext", format]), [PathBuf::from("noext.cpp.gcc.json")]);
    for flag in ["-fdiagnostics-format=json", "-fdiagnostics-format=sarif-stderr"] {
        assert!(refuse_descriptions(&["gcc", "-c", "u.c", "-o", "u.o", flag]).is_empty(), "{flag}");
    }
}

#[test]
fn sidecar_flags_cache_as_object_compiles_only() {
    let cases: [&[&str]; 6] = [
        &["--coverage"],
        &["-fprofile-arcs"],
        &["-ftest-coverage"],
        &["-fprofile-generate=profiles"],
        &["-g", "-gsplit-dwarf"],
        &["--serialize-diagnostics", "u.dia"],
    ];
    for flags in cases {
        let compile: Vec<&str> = ["cc", "-c", "u.c", "-o", "u.o"].iter().chain(flags).copied().collect();
        let descs = refuse_descriptions(&compile);
        assert!(descs.is_empty(), "{flags:?} should cache under -c, got: {descs:?}");
        for mode in ["-S", "-E"] {
            let other: Vec<&str> = ["cc", mode, "u.c", "-o", "u.out"].iter().chain(flags).copied().collect();
            let descs = refuse_descriptions(&other);
            assert!(
                descs.iter().any(|d| d.contains("outside -c")),
                "{flags:?} under {mode} should refuse, got: {descs:?}"
            );
        }
    }
}

#[test]
fn sidecars_are_named_after_the_object() {
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        "src/u.c",
        "-o",
        "out/u.c.o",
        "--coverage",
        "-g",
        "-gsplit-dwarf",
        "--serialize-diagnostics",
        "diag/u.dia",
    ]))
    .unwrap();
    let dwo = if cfg!(target_os = "macos") {
        CcSidecarPresence::IfWritten
    } else {
        CcSidecarPresence::Required
    };
    let sidecar = |role, path: &str, presence| CcSidecarOutput {
        role,
        path: PathBuf::from(path),
        presence,
    };
    assert_eq!(
        parsed.sidecar_outputs(),
        vec![
            sidecar(CcSidecar::CoverageNotes, "out/u.c.gcno", CcSidecarPresence::Required),
            sidecar(CcSidecar::SplitDwarf, "out/u.c.dwo", dwo),
            sidecar(CcSidecar::SerializedDiagnostics, "diag/u.dia", CcSidecarPresence::Required),
        ]
    );
    let default = CcArgs::parse(&s(&["cc", "-c", "src/u.c", "-ftest-coverage", "-gsplit-dwarf"])).unwrap();
    assert_eq!(
        default.sidecar_outputs(),
        vec![
            sidecar(CcSidecar::CoverageNotes, "u.gcno", CcSidecarPresence::Required),
            sidecar(CcSidecar::SplitDwarf, "u.dwo", CcSidecarPresence::IfWritten),
        ]
    );
    let arcs_only = CcArgs::parse(&s(&["cc", "-c", "u.c", "-fprofile-arcs"])).unwrap();
    assert_eq!(arcs_only.sidecar_outputs(), Vec::new());
    assert!(
        parsed.compiler_output_paths().contains(&PathBuf::from("diag/u.dia")),
        "an existing sidecar path must get the same passthrough checks as the object"
    );
}

#[test]
fn serialized_diagnostics_path_stays_out_of_the_preprocess_and_probe_argv() {
    let parsed = CcArgs::parse(&s(&[
        "clang",
        "-c",
        "u.c",
        "-o",
        "u.o",
        "--serialize-diagnostics",
        "u.dia",
        "-serialize-diagnostics",
        "v.dia",
    ]))
    .unwrap();
    assert_eq!(parsed.serialize_diagnostics, Some(PathBuf::from("v.dia")));
    for argv in [build_preprocess_args(&parsed), parsed.config_args()] {
        assert!(
            !argv.iter().any(|arg| arg.ends_with(".dia") || arg.contains("serialize")),
            "{argv:?}"
        );
    }
}

#[test]
fn profile_directories_preserve_paths_and_generation_locations() {
    for program in ["gcc", "clang", "cc"] {
        for flags in [
            vec!["--coverage", "-fprofile-dir=profiles"],
            vec!["-fprofile-arcs", "-ftest-coverage", "-fprofile-dir=profiles"],
            vec!["-fprofile-generate=profiles"],
            vec!["-fprofile-generate=/absolute/profiles", "-ftest-coverage"],
        ] {
            let parse = |cwd: &str, object, flags: &[&str]| {
                let env = InvocationEnv::from_parts([("PATH", "")], Some(PathBuf::from(cwd)), None, PathBuf::from(cwd));
                let mut args = vec![program, "-c", "u.c", "-o", object];
                args.extend_from_slice(flags);
                CcArgs::parse_for(&s(&args), &env).unwrap()
            };
            let parsed = parse("/a", "out/u.o", &flags);
            assert!(parsed.refuse_reasons(&[]).is_empty(), "{program} {flags:?}");
            assert_ne!(cc_sidecar_key(&parsed), cc_sidecar_key(&parse("/b", "out/u.o", &flags)), "cwd must distinguish runtime paths: {flags:?}");
            assert_ne!(cc_sidecar_key(&parsed), cc_sidecar_key(&parse("/a", "other/u.o", &flags)), "the object selects the gcda filename: {flags:?}");
            let maps = vec![CcPrefixMap { from: "/absolute".into(), to: "/mapped".into() }];
            let raw = cc_raw_flags_for_key(&parsed, &maps);
            assert_eq!(raw, flags.iter().map(|flag| flag.as_bytes().to_vec()).collect::<Vec<_>>());
            let changed: Vec<_> = flags.iter().map(|flag| flag.replace("profiles", "other")).collect();
            let changed: Vec<_> = changed.iter().map(String::as_str).collect();
            assert_ne!(raw, cc_raw_flags_for_key(&parse("/a", "out/u.o", &changed), &maps));
            let notes = flags.iter().any(|flag| ["--coverage", "-ftest-coverage"].contains(flag));
            assert_eq!(parsed.sidecar_outputs().len(), usize::from(notes));
            if notes {
                assert_eq!(parsed.sidecar_outputs()[0].path, PathBuf::from("out/u.gcno"));
                assert_eq!(parsed.sidecar_outputs()[0].presence, CcSidecarPresence::Required);
            }
        }
        for flag in ["-fprofile-dir=", "-fprofile-generate=", "-fprofile-generate", "-fprofile-prefix-path=/a"] {
            assert!(!CcArgs::parse(&s(&[program, flag, "-c", "u.c", "-o", "u.o"])).unwrap().refuse_reasons(&[]).is_empty(), "{flag} must refuse");
        }
    }
}

#[test]
fn sidecar_key_folds_the_locations_outputs_embed() {
    let key = |cwd: &str, args: &[&str]| {
        let env = InvocationEnv::from_parts([("PATH", "")], Some(PathBuf::from(cwd)), None, PathBuf::from(cwd));
        cc_sidecar_key(&CcArgs::parse_for(&s(args), &env).unwrap())
    };
    assert_eq!(key("/a", &["cc", "-c", "u.c", "-o", "u.o", "-g"]), None);

    let coverage = ["cc", "-c", "u.c", "-o", "a/u.o", "--coverage"];
    assert_ne!(key("/a", &coverage), key("/b", &coverage), "the notes record the directory");
    assert_ne!(
        key("/a", &coverage),
        key("/a", &["cc", "-c", "u.c", "-o", "b/u.o", "--coverage"]),
        "the object names its .gcda"
    );
    let arcs = ["cc", "-c", "u.c", "-o", "a/u.o", "-fprofile-arcs"];
    assert_ne!(key("/a", &arcs), key("/b", &arcs));

    let split = ["cc", "-c", "u.c", "-o", "a/u.o", "-g", "-gsplit-dwarf"];
    assert_eq!(key("/a", &split), key("/b", &split), "the compilation directory is prefix-mapped");
    assert_ne!(
        key("/a", &split),
        key("/a", &["cc", "-c", "u.c", "-o", "b/u.o", "-g", "-gsplit-dwarf"]),
        "the object names its .dwo"
    );

    let dia = |path| key("/a", &["cc", "-c", "u.c", "-o", "u.o", "--serialize-diagnostics", path]);
    assert!(dia("x.dia").is_some());
    assert_eq!(dia("x.dia"), dia("y.dia"), "the .dia path is not in any output");
}

#[test]
fn sidecars_store_only_when_this_compile_wrote_them() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let env = InvocationEnv::from_parts([("PATH", "")], Some(root.clone()), None, root.clone());
    let parsed = CcArgs::parse_for(&s(&["cc", "-c", "u.c", "-o", "u.o", "--coverage", "-gsplit-dwarf"]), &env).unwrap();
    let notes = env.resolve(Path::new("u.gcno")).unwrap();
    let dwo = env.resolve(Path::new("u.dwo")).unwrap();

    let before = snapshot_cc_sidecars(&parsed);
    let error = discover_cc_sidecars(before).unwrap_err();
    assert!(error.contains("did not write"), "{error}");

    let before = snapshot_cc_sidecars(&parsed);
    fs::write(&notes, "notes").unwrap();
    let stored = |found: Vec<Artifact>| {
        found
            .into_iter()
            .map(|artifact| (artifact.store_name, artifact.path))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        stored(discover_cc_sidecars(before).unwrap()),
        vec![("sidecar.gcno".to_string(), notes.clone())],
        "a .dwo the compiler may skip is left out when it did"
    );

    let before = snapshot_cc_sidecars(&parsed);
    fs::write(&dwo, "dwarf").unwrap();
    fs::write(&notes, "rewritten").unwrap();
    assert_eq!(
        stored(discover_cc_sidecars(before).unwrap()),
        vec![("sidecar.gcno".to_string(), notes.clone()), ("sidecar.dwo".to_string(), dwo.clone())]
    );

    let before = snapshot_cc_sidecars(&parsed);
    fs::write(&notes, "fresh notes").unwrap();
    let error = discover_cc_sidecars(before).unwrap_err();
    assert!(error.contains("unchanged"), "a .dwo an earlier build left must not be stored: {error}");
}

#[test]
fn report_outputs_key_literal_paths_and_restore_each_role() {
    use crate::probe::ProbedFamily;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let env = InvocationEnv::from_parts([("PATH", "")], Some(root.clone()), None, root.clone());
    for (flag, family, path, role) in [
        ("-fstack-usage", ProbedFamily::Gnu, "a.b.su", CcSidecar::StackUsage),
        ("-fsave-optimization-record", ProbedFamily::Clang, "a.b.opt.yaml", CcSidecar::OptimizationRecord),
        ("-fcallgraph-info=su,da", ProbedFamily::Gnu, "a.b.ci", CcSidecar::Callgraph),
        ("-Wa,-adhln=listing.txt", ProbedFamily::Gnu, "listing.txt", CcSidecar::AssemblerListing),
    ] {
        let mut parsed = CcArgs::parse_for(&s(&["cc", "-c", "src/u.c", "-o", "a.b.o", flag]), &env).unwrap();
        parsed.probed_family = Some(family);
        assert!(parsed.refuse_reasons(&[]).is_empty(), "{flag}");
        assert!(!cc_direct_key_shape_ok(&parsed));
        assert_eq!(parsed.sidecar_outputs(), [CcSidecarOutput { role, path: path.into(), presence: CcSidecarPresence::Required }]);
        assert!(parsed.compiler_output_paths().contains(&PathBuf::from(path)));
        assert!(!build_preprocess_args(&parsed).contains(&flag.to_string()));
        assert!(!parsed.config_args().contains(&flag.to_string()));
        let key = cc_raw_flags_for_key(&parsed, &[]);
        let mut changed = parsed.clone();
        *changed.rest.iter_mut().find(|arg| *arg == "a.b.o").unwrap() = "other.o".into();
        assert_ne!(key, cc_raw_flags_for_key(&changed, &[]));
        let snapshots = snapshot_cc_sidecars(&parsed);
        assert!(discover_cc_sidecars(snapshots.clone()).is_err());
        fs::write(root.join(path), "report\n").unwrap();
        let artifacts = discover_cc_sidecars(snapshots).unwrap();
        assert_eq!(artifacts.len(), 1);
        assert_eq!(artifacts[0].store_name, role.store_name());
        assert_eq!(CcSidecar::from_store_name(role.store_name()), Some(role));
        assert!(discover_cc_sidecars(snapshot_cc_sidecars(&parsed)).is_err());
    }
    let mut aux = CcArgs::parse_for(&s(&["gcc", "-c", "u.c", "-aux-info", "declarations.c", "-o", "u.o"]), &env).unwrap();
    aux.probed_family = Some(ProbedFamily::Gnu);
    assert_eq!(aux.sources, [PathBuf::from("u.c")]);
    assert!(aux.refuse_reasons(&[]).is_empty());
    assert_eq!(aux.sidecar_outputs()[0].path, PathBuf::from("declarations.c"));
    assert!(discover_cc_sidecars(snapshot_cc_sidecars(&aux)).unwrap().is_empty());
    for args in [build_preprocess_args(&aux), aux.config_args()] {
        assert!(!args.iter().any(|arg| arg == "-aux-info" || arg == "declarations.c"));
    }
    for flag in ["-fopt-info", "-Wa,-adhln"] {
        let mut parsed = CcArgs::parse_for(&s(&["gcc", "-c", "u.c", flag]), &env).unwrap();
        parsed.probed_family = Some(ProbedFamily::Gnu);
        assert!(parsed.refuse_reasons(&[]).is_empty());
        assert!(parsed.sidecar_outputs().is_empty());
    }
}

#[test]
fn listing_sources_must_be_tracked_and_memos_literal() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let env = InvocationEnv::from_parts([("SOURCE_DATE_EPOCH", "1")], Some(root.clone()), None, root.clone());
    let program = std::env::current_exe().unwrap();
    let parse = |flags: &[&str]| {
        let mut args = vec![program.to_string_lossy().into_owned()];
        args.extend(s(&["-g", "-c", "u.c", "-o", "u.o"]));
        args.extend(s(flags));
        CcArgs::parse_for(&args, &env).unwrap()
    };
    let plain = parse(&[]);
    for flag in ["-Wa,-adhln", "-Wa,-adhln=listing.txt"] {
        let parsed = parse(&[flag]);
        let inputs = vec![root.join("u.c")];
        for text in ["", "# 0 \"<built-in>\"\n# 1 \"u.c\"\nint u;\n"] {
            cc_check_listing_inputs(&parsed, text.as_bytes(), &inputs).unwrap();
        }
        for text in ["# 1 \"orig.y\"\nint u;\n", "#line 1 \"<built-in>\"\nint u;\n", "# 1 \"u.c\"\n.file 2 \"orig.y\"\n", "# 1 \"u.c\"\nasm(\".fi\" \"le 2 \\\"orig.y\\\"\");\n"] {
            assert!(cc_check_listing_inputs(&parsed, text.as_bytes(), &inputs).is_err(), "{text}");
            cc_check_listing_inputs(&plain, text.as_bytes(), &inputs).unwrap();
        }
        cc_check_listing_inputs(&parsed, b"# 1 \"orig.y\"\nint u;\n", &[root.join("orig.y")]).unwrap();
        let key = cc_preprocess_memo_key(&parsed, &[], "test").unwrap();
        assert_ne!(key, cc_preprocess_memo_key(&plain, &[], "test").unwrap());
        let mut changed = parsed.clone();
        *changed.rest.iter_mut().find(|arg| *arg == "u.o").unwrap() = "elsewhere.o".into();
        assert_ne!(key, cc_preprocess_memo_key(&changed, &[], "test").unwrap());
    }
}

#[cfg(unix)]
#[test]
fn real_probe_refuses_untracked_listing_sources() {
    let _lock = crate::test_support::process_state_test_lock();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let env = InvocationEnv::from_parts(std::env::vars_os(), Some(root.clone()), None, root.clone());
    let source = root.join("u.c");
    let outside = root.join("orig.y");
    for flag in ["-Wa,-adhln", "-Wa,-adhln=listing.txt"] {
        let parsed = CcArgs::parse_for(&s(&["cc", "-g", flag, "-c", "u.c", "-o", "u.o"]), &env).unwrap();
        let probe = || preprocess_hash(&parsed, &[], &crate::cache_key::FileHasher::new_for(&env), None);
        for text in ["int u;\n", "\n"] {
            fs::write(&source, text).unwrap();
            probe().unwrap();
        }
        fs::write(&source, "#line 1 \"orig.y\"\nint u;\n").unwrap();
        let error = probe().unwrap_err().to_string();
        assert!(error.contains("outside the read set"), "{error}");
        fs::write(&outside, "/* NEW */\n").unwrap();
        let error = probe().unwrap_err().to_string();
        assert!(error.contains("outside the read set"), "{error}");
        fs::write(&source, "#include \"orig.y\"\n#line 1 \"orig.y\"\nint u;\n").unwrap();
        probe().unwrap();
    }
}

#[test]
fn report_outputs_refuse_unproven_shapes() {
    use crate::probe::ProbedFamily;
    for flags in [
        vec!["-fstack-usage", "-flto"],
        vec!["-fstack-usage", "-dumpbase", "other"],
        vec!["-fopt-info-optimized=remarks.txt"],
        vec!["-aux-info"], vec!["-aux-info", ""], vec!["-aux-info", "-"],
        vec!["-Wa,-adhln="], vec!["-Wa,-adhln=-"],
        vec!["-Wa,-adhln", "-Wa,-adhln=other.txt"],
        vec!["-fstack-usage", "-Xclang", "-emit-llvm"],
    ] {
        let mut args = s(&["gcc", "-c", "u.c"]);
        args.extend(s(&flags));
        let mut parsed = CcArgs::parse(&args).unwrap();
        parsed.probed_family = Some(ProbedFamily::Gnu);
        assert!(!parsed.refuse_reasons(&[]).is_empty(), "{flags:?}");
    }
    for flag in ["-fstack-usage", "-fsave-optimization-record", "-fcallgraph-info", "-Wa,-adhln", "-fopt-info"] {
        for mode in ["-E", "-S"] {
            let parsed = CcArgs::parse(&s(&["gcc", mode, "u.c", "-o", "u.out", flag])).unwrap();
            assert!(parsed.refuse_reasons(&[]).iter().any(|r| r.description().contains("outside -c")));
        }
        let mut parsed = CcArgs::parse(&s(&["cc", "-c", "u.c", flag])).unwrap();
        parsed.probed_family = None;
        assert!(!parsed.refuse_reasons(&[]).is_empty());
        parsed.probed_family = Some(if flag == "-fsave-optimization-record" { ProbedFamily::Gnu } else { ProbedFamily::Clang });
        assert!(!parsed.refuse_reasons(&[]).is_empty());
    }
}

#[test]
fn header_languages_build_a_pch_and_include_pch_consumers_compile() {
    for language in ["c-header", "c++-header", "objective-c-header", "objective-c++-header"] {
        for mode in [&[][..], &["-c"]] {
            let args: Vec<&str> = ["clang", "-x", language, "pch.h", "-o", "pch.h.pch"].iter().chain(mode).copied().collect();
            let parsed = CcArgs::parse(&s(&args)).unwrap();
            assert_eq!(parsed.mode, CompileMode::Precompile, "{args:?}");
            assert_eq!(parsed.sources, vec![PathBuf::from("pch.h")]);
            assert!(parsed.refuse_reasons(&[]).is_empty(), "{args:?}: {:?}", parsed.refuse_reasons(&[]));
        }
    }
    let default_output = CcArgs::parse(&s(&["clang", "-x", "c-header", "pch.h"])).unwrap();
    assert_eq!(default_output.compiler_output_paths(), vec![PathBuf::from("pch.h.gch")]);
    assert!(refuse_descriptions(&["clang", "-x", "c-header", "pch.h"]).iter().any(|d| d.contains("precompiled header without -o")));
    let chained = ["clang", "-include-pch", "a.pch", "-x", "c-header", "b.h", "-o", "b.pch"];
    assert!(refuse_descriptions(&chained).iter().any(|d| d.contains("another PCH")));

    let consumer = CcArgs::parse(&s(&["clang", "-include-pch", "p.pch", "-c", "u.c", "-o", "u.o"])).unwrap();
    assert_eq!(consumer.include_pch, Some(PathBuf::from("p.pch")));
    assert_eq!(consumer.sources, vec![PathBuf::from("u.c")]);
    assert!(consumer.refuse_reasons(&[]).is_empty(), "{:?}", consumer.refuse_reasons(&[]));
    let assembly = ["clang", "-include-pch", "p.pch", "-S", "u.c", "-o", "u.s"];
    assert!(refuse_descriptions(&assembly).iter().any(|d| d.contains("precompiled")));
}

#[test]
fn cc1_spelled_pch_consumers_compile_like_the_driver_spelling() {
    let consumer = [
        "clang", "-Xclang", "-include-pch", "-Xclang", "p.pch", "-Xclang", "-include", "-Xclang", "p.hxx",
        "-c", "u.cpp", "-o", "u.o",
    ];
    let parsed = CcArgs::parse(&s(&consumer)).unwrap();
    assert_eq!(parsed.include_pch, Some(PathBuf::from("p.pch")));
    assert_eq!(parsed.sources, vec![PathBuf::from("u.cpp")]);
    assert!(parsed.refuse_reasons(&[]).is_empty(), "{:?}", parsed.refuse_reasons(&[]));

    let assembly = ["clang", "-Xclang", "-include-pch", "-Xclang", "p.pch", "-S", "u.c", "-o", "u.s"];
    assert!(refuse_descriptions(&assembly).iter().any(|d| d.contains("precompiled")));
    let unpaired = ["clang", "-Xclang", "-include-pch", "p.pch", "-c", "u.c", "-o", "u.o"];
    assert!(!refuse_descriptions(&unpaired).is_empty());
}

#[test]
fn refuses_precompiled_headers() {
    // The `-include foo.pch` form
    let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-include", "stdafx.pch"]);
    assert!(
        descs.iter().any(|d| d.contains("precompiled")),
        "expected PCH refuse, got: {descs:?}"
    );
    // The explicit `-emit-pch` form
    let descs = refuse_descriptions(&["cc", "-c", "foo.h", "-emit-pch"]);
    assert!(
        descs.iter().any(|d| d.contains("precompiled")),
        "expected PCH refuse for -emit-pch, got: {descs:?}"
    );
    // The long spellings model as PreprocessorCaptured (#580), so the
    // PCH refusal has to recognize them too — otherwise a PCH walks
    // straight past the flag classifier.
    for args in [
        vec!["cc", "-c", "foo.c", "--include=stdafx.pch"],
        vec!["cc", "-c", "foo.c", "--include", "stdafx.gch"],
    ] {
        let descs = refuse_descriptions(&args);
        assert!(
            descs.iter().any(|d| d.contains("precompiled")),
            "expected PCH refuse for {args:?}, got: {descs:?}"
        );
    }
}

/// aws-lc-sys 0.43 compiles its BoringSSL symbol-prefixing TUs with
/// `--include=<generated-include>/boringssl_prefix_symbols*.h` and its
/// jitterentropy TUs with `-fwrapv --param ssp-buffer-size=4`. None of
/// those classified before #580, so ~62 TUs passed through uncached, the
/// `.a` diverged per checkout, and the `extern:` content hash re-keyed
/// the entire rustls/TLS subtree above it.
#[test]
fn caches_aws_lc_sys_prefix_symbols_and_jitterentropy_flags_issue_580() {
    let prefix_header = "/cargo/registry/src/index.crates.io-1/aws-lc-sys-0.43.0/\
             generated-include/openssl/boringssl_prefix_symbols.h";
    let joined_include = format!("--include={prefix_header}");
    for args in [
        vec!["cc", "-c", "bcm.c", "-o", "bcm.o", &joined_include],
        vec![
            "cc",
            "-c",
            "bcm.c",
            "-o",
            "bcm.o",
            "--include",
            prefix_header,
        ],
        vec![
            "cc",
            "-c",
            "jitterentropy-base.c",
            "-o",
            "je.o",
            "-fwrapv",
            "--param",
            "ssp-buffer-size=4",
            "-O0",
        ],
        // Joined `--param=`, and the opposite `-fwrapv` polarity, so the
        // missed-polarity passthrough class can't reappear here.
        vec![
            "cc",
            "-c",
            "jitterentropy-base.c",
            "-o",
            "je.o",
            "-fno-wrapv",
            "--param=ssp-buffer-size=4",
            "-O0",
        ],
    ] {
        let descs = refuse_descriptions(&args);
        assert!(
            descs.is_empty(),
            "aws-lc-sys invocation must cache, got: {descs:?} for {args:?}"
        );
    }
}

/// aws-lc-sys 0.44 adds `-fsanitize-undefined-strip-path-components=-1`
/// to the same jitterentropy TUs as #580's `-fwrapv --param` flags once a
/// compile probe confirms clang support (#840). The option only strips
/// path components from UBSan check metadata, but that still changes
/// object bytes, so it is keyed: CapturedByProbe, with Apple clang
/// forwarding the value verbatim into the resolved `-cc1` tokens.
#[test]
fn caches_aws_lc_sys_ubsan_strip_path_components_issue_840() {
    let flag = "-fsanitize-undefined-strip-path-components=-1";
    assert_eq!(
        classify_cc_flag(flag, Dialect::Gnu),
        Some(FlagClass::CapturedByProbe),
        "{flag} must key through the resolved invocation"
    );
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        "jitterentropy-base.c",
        "-o",
        "je.o",
        "-fwrapv",
        "--param",
        "ssp-buffer-size=4",
        flag,
        "-O0",
    ]))
    .unwrap();
    assert!(
        parsed.refuse_reasons(&[]).is_empty(),
        "aws-lc-sys 0.44 jitterentropy invocation must cache: {:?}",
        parsed.refuse_reasons(&[])
    );
    // Probe-captured ⇒ the resolved invocation is required to key; an
    // unresolvable probe refuses rather than under-keys.
    assert!(cc_flags_need_resolved_invocation(&parsed));
}

/// The #840 row is exact on the one observed value. Other values — and
/// the value-less spelling clang rejects outright — stay refused until a
/// workload needs them, the same evidence-scoping as `-gdwarf-4`.
#[test]
fn ubsan_strip_path_components_other_spellings_still_refuse_issue_840() {
    for flag in [
        "-fsanitize-undefined-strip-path-components",
        "-fsanitize-undefined-strip-path-components=0",
        "-fsanitize-undefined-strip-path-components=2",
        "-fsanitize-undefined-strip-path-components=-2",
    ] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            None,
            "{flag} is not modeled and must keep refusing"
        );
    }
}

/// Firefox enables Clang's automatic-variable pattern initialization as a
/// hardening mode (#849). It affects generated code, and Clang preserves
/// the option verbatim in the resolved `-cc1` invocation, so it must be
/// accepted as probe-keyed rather than passed through.
#[test]
fn caches_trivial_auto_var_init_pattern_issue_849() {
    assert_eq!(
        classify_cc_flag("-ftrivial-auto-var-init=zero", Dialect::Gnu),
        Some(FlagClass::CapturedByProbe),
        "Chromium's zero-initialization mode keys through the resolved invocation too"
    );
    let flag = "-ftrivial-auto-var-init=pattern";
    assert_eq!(
        classify_cc_flag(flag, Dialect::Gnu),
        Some(FlagClass::CapturedByProbe),
        "{flag} must key through the resolved invocation"
    );
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", flag, "-O0"])).unwrap();
    assert!(
        parsed.refuse_reasons(&[]).is_empty(),
        "Firefox compile with {flag} must cache: {:?}",
        parsed.refuse_reasons(&[])
    );
    assert!(cc_flags_need_resolved_invocation(&parsed));
}

/// The #849 row intentionally covers only the reported mode. Other valid
/// Clang modes and malformed neighbouring spellings remain conservative
/// passthroughs instead of being accepted by a broad prefix.
#[test]
fn trivial_auto_var_init_other_spellings_still_refuse_issue_849() {
    for flag in [
        "-ftrivial-auto-var-init",
        "-ftrivial-auto-var-init=uninitialized",
        "-ftrivial-auto-var-init=patterns",
    ] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            None,
            "{flag} is not modeled and must keep refusing"
        );
    }
}

/// `--include=` is modeled by the `=`-anchored prefix precisely so its
/// unmodeled `--include-*` neighbours keep refusing. Nothing about
/// forced includes says anything about include *paths* or prefix
/// mapping, and quietly sweeping them in would be an under-key.
#[test]
fn long_include_row_does_not_swallow_neighbouring_options_issue_580() {
    for flag in [
        "--include-directory=/tmp/inc",
        "--include-directory-after=/tmp/inc",
        "--include-with-prefix=/tmp/inc",
        "--include-barrier",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", flag]);
        assert!(
            descs.iter().any(|d| d.contains(flag)),
            "{flag} must still refuse as unmodeled, got: {descs:?}"
        );
    }
}

#[test]
fn refuses_modules() {
    for flag in &["-fmodules", "-fcxx-modules"] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.cpp", flag]);
        assert!(
            descs.iter().any(|d| d.contains("modules")),
            "expected modules refuse for {flag}, got: {descs:?}"
        );
    }
}

#[test]
fn recorded_switches_key_the_literal_invocation() {
    let key = |cwd: &str, args: &[&str], maps: &[CcPrefixMap]| {
        let env = InvocationEnv::from_parts([("PATH", "")], Some(PathBuf::from(cwd)), None, PathBuf::from(cwd));
        let parsed = CcArgs::parse_for(&s(args), &env).unwrap();
        assert!(parsed.refuse_reasons(&[]).is_empty());
        assert!(!cc_direct_key_shape_ok(&parsed));
        cc_raw_flags_for_key(&parsed, maps)
    };
    let args = ["clang", "-frecord-gcc-switches", "-Ia", "-c", "u.c", "-o", "a.o"];
    let original = key("/a", &args, &[]);
    assert_eq!(original, key("/a", &args, &[]));
    for changed in [
        ["clang", "-frecord-gcc-switches", "-Ib", "-c", "u.c", "-o", "a.o"],
        ["clang", "-frecord-gcc-switches", "-Ia", "-c", "u.c", "-o", "b.o"],
        ["clang", "-frecord-gcc-switches", "-Ia", "-c", "./u.c", "-o", "a.o"],
    ] {
        assert_ne!(original, key("/a", &changed, &[]));
    }
    assert_ne!(original, key("/b", &args, &[]));
    assert_ne!(original, key("/a", &args, &[CcPrefixMap { from: "/a".into(), to: "/mapped".into() }]));
    let plain = CcArgs::parse(&s(&["clang", "-Ia", "-c", "u.c", "-o", "a.o"])).unwrap();
    assert!(cc_raw_flags_for_key(&plain, &[]).is_empty());
    assert!(cc_direct_key_shape_ok(&plain));
}

#[test]
fn llvm_emission_keys_literal_source_paths_and_models_outputs() {
    for (mode, ext) in [("-c", "bc"), ("-S", "ll")] {
        let parse = |source: &str, cwd: &str| {
            let env = InvocationEnv::from_parts([("PATH", "")], Some(PathBuf::from(cwd)), None, PathBuf::from(cwd));
            let mut parsed = CcArgs::parse_for(&s(&["cc", "-emit-llvm", mode, source]), &env).unwrap();
            parsed.probed_family = Some(crate::probe::ProbedFamily::Clang);
            parsed
        };
        let parsed = parse("u.c", "/a");
        assert!(parsed.refuse_reasons(&[]).is_empty(), "{:?}", parsed.refuse_reasons(&[]));
        let expected = PathBuf::from(format!("u.{ext}"));
        assert_eq!(parsed.object_output_path(), Some(expected.clone()));
        assert_eq!(parsed.compiler_output_paths(), vec![expected]);
        assert!(!cc_direct_key_shape_ok(&parsed));
        assert!(!build_preprocess_args(&parsed).contains(&"-emit-llvm".to_string()));
        let key = cc_raw_flags_for_key(&parsed, &[]);
        assert_eq!(key, cc_raw_flags_for_key(&parse("u.c", "/a"), &[]));
        assert_ne!(key, cc_raw_flags_for_key(&parse("./u.c", "/a"), &[]));
        assert_ne!(key, cc_raw_flags_for_key(&parse("u.c", "/b"), &[]));
        assert_ne!(key, cc_raw_flags_for_key(&parsed, &[CcPrefixMap { from: "/a".into(), to: "/mapped".into() }]));
        for family in [None, Some(crate::probe::ProbedFamily::Gnu)] {
            let mut unknown = parsed.clone();
            unknown.probed_family = family;
            assert!(!unknown.refuse_reasons(&[]).is_empty());
        }
        for lto in ["-flto", "-flto=thin", "-fno-lto"] {
            let mut changed = parsed.clone();
            changed.rest.push(lto.into());
            assert!(changed.refuse_reasons(&[]).is_empty());
            assert_ne!(key, cc_raw_flags_for_key(&changed, &[]));
        }
    }
    let mut invalid = wp_args_for_family(&["cc", "-emit-llvm", "-E", "u.c"], Some(crate::probe::ProbedFamily::Clang));
    assert!(!invalid.refuse_reasons(&[]).is_empty());
    invalid.sources.clear();
    assert!(!invalid.refuse_reasons(&[]).is_empty());
}

#[test]
fn sanitizer_coverage_lists_are_raw_keyed() {
    for flag in ["-fsanitize-coverage=trace-pc", "-fsanitize-coverage=trace-pc-guard", "-fsanitize-coverage=inline-8bit-counters,pc-table,trace-cmp"] {
        let parsed = CcArgs::parse(&s(&["clang", flag, "-fsanitize=fuzzer-no-link", "-c", "u.c", "-o", "u.o"])).unwrap();
        assert!(parsed.refuse_reasons(&[]).is_empty());
        assert_eq!(cc_raw_flags_for_key(&parsed, &[]), vec![flag.as_bytes().to_vec(), b"-fsanitize=fuzzer-no-link".to_vec()]);
    }
    for flag in ["-fsanitize-coverage=", "-fsanitize-coverage=trace-cmp,", "-fsanitize-coverage=trace-loads"] {
        assert!(!refuse_descriptions(&["clang", flag, "-c", "u.c", "-o", "u.o"]).is_empty());
    }
}

#[test]
fn refuses_output_to_stdout() {
    let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "-"]);
    assert!(
        descs.iter().any(|d| d.contains("stdout")),
        "expected stdout-output refuse, got: {descs:?}"
    );
}

#[test]
fn refuses_flags_unclassified_in_cc_flags_table() {
    // Flags whose object-file effect kache does not capture in the
    // cache key — i.e. no row in `CC_FLAGS` matches them. Each
    // would miscache → must passthrough. Spans every shape, not
    // just `-f…` / `-m…`: unmodeled optimization / debug variants,
    // cross-targets, profiling.
    for flag in &[
        // unmodeled -f… / -m… codegen flags. (-ffast-math / -fno-finite-math-only
        // / -mrecip= are now CapturedByProbe — modeled from the Firefox bench — so
        // they are deliberately NOT here; these remain genuinely unmodeled.)
        "-fsanitize-coverage=trace-loads",
        "-fno-PIC",
        "-mtune=skylake",
        // unmodeled optimization / debug variants
        "-Ofast",
        "-gdwarf-5",
        "-ggdb",
        "-gz=zstd",
        // profiling instrumentation
        "-pg",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", flag]);
        assert!(
            descs.iter().any(|d| d.contains("unsupported flag")),
            "expected classifier refuse for {flag}, got: {descs:?}"
        );
    }
}

#[test]
fn cc_flags_table_classifies_known_cache_safe_flags() {
    // Flags kache fully accounts for: modeled codegen (opt / debug
    // / std / pic / arch), preprocessor-captured (defines /
    // includes / sysroot), and no-object-effect (warnings /
    // dep-info / mechanics). None should trip the classifier.
    for flag in &[
        "-O2",
        "-O0",
        "-Og",
        "-g",
        "-g2",
        "-std=c11",
        "-fPIC",
        "-fpic", // modeled codegen
        "-DFOO=1",
        "-Iinclude",
        "-isystem",
        "-include",
        "-nostdinc",
        "-undef", // preprocessor
        "-Wall",
        "-Wextra",
        "-Werror",
        "-Wno-unused",
        "-w",
        "-pedantic", // diagnostics
        "-pipe",
        "-P",
        "-MMD",
        "-MF",
        "-fdiagnostics-color", // mechanics / dep-info / diag
        // fast-math family (CapturedByProbe) — modeled from the LLVM/Firefox
        // benches; each forwards to -cc1 so the resolved-token hash keys it.
        "-ffast-math",
        "-ftrapping-math",
        "-fno-trapping-math",
        "-funsafe-math-optimizations",
        "-freciprocal-math",
        "-fno-signed-zeros",
        "-ffinite-math-only",
        "-fno-finite-math-only",
        "-frounding-math",
        "-fsignaling-nans",
        "-fno-fast-math",
        // frame-pointer + x86 codec ISA flags (Firefox nightly bench)
        "-fomit-frame-pointer",
        "-mavx",
        "-mbmi2",
        "-mf16c",
        "-mssse3",
        "-mfma",
        "-mavx512f",
        "-mavxvnni",
        "-mno-sse3",
        // zstd-sys merge-all-constants knob (#856)
        "-fmerge-all-constants",
        "-fno-merge-all-constants",
        // Firefox / lance 0.20 nightly passthroughs
        "-funroll-loops",
        "-fno-unroll-loops",
        "-fno-stack-protector",
        "-fstack-protector",
        "-fstack-protector-strong",
        "-fno-asynchronous-unwind-tables",
        "-fasynchronous-unwind-tables",
        "--",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", flag]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} is cache-safe and must NOT trip the classifier, got: {descs:?}"
        );
    }
}

/// Issue #424/#438 — Firefox's Windows clang-cl build passes
/// `-fansi-escape-codes` as a *bare* driver flag (not `-Xclang`
/// forwarded). It only forces ANSI color escapes in diagnostics, so it
/// has no object effect and must classify as `NoObjectEffect` in both
/// dialects — exactly like its sibling `-fcolor-diagnostics`. (#430's
/// codegen-knob refactor dropped this row; #438 restores it.)
#[test]
fn bare_fansi_escape_codes_is_inert_issue_424() {
    assert_eq!(
        classify_cc_flag("-fansi-escape-codes", Dialect::Gnu),
        Some(FlagClass::NoObjectEffect)
    );
    assert_eq!(
        classify_cc_flag("-fansi-escape-codes", Dialect::Cl),
        Some(FlagClass::NoObjectEffect)
    );
}

/// Issue #424/#438 — the remaining Firefox/Windows diagnostics + codegen
/// knobs surfaced in the bench log (`-fansi-escape-codes` bare alongside
/// `-ffp-contract=off`) must all classify so the TU caches instead of
/// passing through as "unsupported flag(s)".
#[test]
fn firefox_windows_remaining_flags_are_cacheable_issue_424() {
    let descs = refuse_descriptions(&[
        "clang-cl",
        "-c",
        "-TP",
        "-ffp-contract=off",
        "-fansi-escape-codes",
        "-FoBasePrincipal.obj",
        "caps/BasePrincipal.cpp",
    ]);
    assert!(
        !descs.iter().any(|d| d.contains("unsupported flag")),
        "issue #424 flags must all classify; got: {descs:?}"
    );
}

#[test]
fn codegen_knob_stems_classify_in_both_polarities() {
    // The structural guarantee: every codegen-knob stem classifies in BOTH
    // `-f<stem>` and `-fno-<stem>` forms, so a build passing either polarity
    // never silently passes through. This is what `-ftrapping-math` (#422)
    // and `-fomit-frame-pointer` (#426) violated before the stem list — each
    // had only one polarity modeled. A regression that drops a stem (or
    // reverts to one-polarity rows) fails here, not in a 2-hour nightly.
    for stem in &[
        "common",
        "omit-frame-pointer",
        "trapping-math",
        "semantic-interposition",
        "math-errno",
        "merge-all-constants",
        "strict-aliasing",
        "function-sections",
        "data-sections",
        "cxx-exceptions",
        "freestanding",
        "unwind-tables",
        "asynchronous-unwind-tables",
        "unroll-loops",
        "fast-math",
        "finite-math-only",
        "tree-vectorize",
    ] {
        for flag in [format!("-f{stem}"), format!("-fno-{stem}")] {
            let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", &flag]);
            assert!(
                !descs.iter().any(|d| d.contains("unsupported flag")),
                "codegen knob {flag} must classify in both polarities, got: {descs:?}"
            );
        }
    }
    // The polarity matcher must NOT overreach to a non-knob `-f…` flag.
    let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", "-fomit-not-a-knob"]);
    assert!(
        descs.iter().any(|d| d.contains("unsupported flag")),
        "an unknown -f flag must still refuse, got: {descs:?}"
    );
}

#[test]
fn firefox_windows_oy_no_longer_refuses() {
    // clang-cl `-Oy` is the MSVC spelling of `-fomit-frame-pointer`.
    // #285 modeled only `-Oy-` (disable). Firefox Windows still passes
    // the enable polarity on thousands of TUs.
    for flag in ["-Oy", "/Oy"] {
        let descs = refuse_descriptions(&["clang-cl", "-c", "foo.c", "-Fofoo.obj", flag]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "Firefox Windows {flag} must classify, got: {descs:?}"
        );
    }
    let disable = refuse_descriptions(&["clang-cl", "-c", "foo.c", "-Fofoo.obj", "-Oy-"]);
    assert!(
        !disable.iter().any(|d| d.contains("unsupported flag")),
        "-Oy- must stay classified, got: {disable:?}"
    );
}

#[test]
fn firefox_windows_remaining_nightly_flags_classify() {
    // Last firefox-windows scrape after -Oy: -Zl, -fcxx-exceptions,
    // -ffreestanding, /fp:fast, /clang:-fno-finite-math-only, and the
    // dash -Wall group (already NoObjectEffect; pin it on clang-cl).
    for flag in [
        "-Zl",
        "/Zl",
        "-fcxx-exceptions",
        "-fno-cxx-exceptions",
        "-ffreestanding",
        "-fno-freestanding",
        "/fp:fast",
        "-fp:fast",
        "/clang:-fno-finite-math-only",
        "-Wall",
        "-Wno-parentheses",
        "-Wno-unused-function",
        "/Wall",
        "/W4",
    ] {
        let descs = refuse_descriptions(&["clang-cl", "-c", "foo.c", "-Fofoo.obj", flag]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "Firefox Windows {flag} must classify, got: {descs:?}"
        );
    }
    let combo = refuse_descriptions(&[
        "clang-cl",
        "-c",
        "foo.c",
        "-Fofoo.obj",
        "-Oy",
        "-Wall",
        "-Wno-parentheses",
        "-Wno-unused-function",
    ]);
    assert!(
        combo.is_empty(),
        "the 64-TU -Oy + -Wall group must cache, got: {combo:?}"
    );
    let stdout = refuse_descriptions(&["clang-cl", "-E", "foo.c"]);
    assert!(
        !stdout.iter().any(|d| d.contains("to stdout")),
        "-E to stdout must cache, got: {stdout:?}"
    );
}

#[test]
fn firefox_omit_frame_pointer_no_longer_refuses() {
    // -fomit-frame-pointer on ~every Firefox release TU drove the nightly to
    // 80% passthrough (DEGRADED). It and the codec SIMD combo must classify.
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-O2",
        "-fomit-frame-pointer",
        "-mavx",
        "-mbmi2",
        "-mf16c",
    ]);
    assert!(
        !descs.iter().any(|d| d.contains("unsupported flag")),
        "the Firefox omit-fp + SIMD combo must no longer refuse, got: {descs:?}"
    );
}

#[test]
fn cc_rs_no_omit_leaf_frame_pointer_no_longer_refuses_issue_839() {
    // cc-rs emits `-mno-omit-leaf-frame-pointer` when Rust requests forced
    // frame pointers, and in debug-mode tool setup — every aws-lc-sys TU
    // of a macOS debug build passed through on it (#839). The flag is
    // CapturedByProbe: it must classify clean AND force the resolved
    // invocation (clang `-###` resolves it to `-mframe-pointer=all`,
    // against the default `-mframe-pointer=non-leaf`, so the key
    // separates the two codegen modes; an unresolvable probe refuses
    // fail-closed instead of under-keying).
    let argv = s(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-O0",
        "-fno-omit-frame-pointer",
        "-mno-omit-leaf-frame-pointer",
    ]);
    let parsed = CcArgs::parse(&argv).unwrap();
    assert!(
        parsed.refuse_reasons(&[]).is_empty(),
        "the cc-rs forced-frame-pointer invocation must cache: {:?}",
        parsed.refuse_reasons(&[])
    );
    assert!(
        cc_flags_need_resolved_invocation(&parsed),
        "-mno-omit-leaf-frame-pointer must force the resolved invocation"
    );
    // The related-but-distinct gcc spelling stays unmodeled.
    assert_eq!(
        classify_cc_flag("-momit-leaf-frame-pointer", Dialect::Gnu),
        None,
        "-momit-leaf-frame-pointer is not modeled and must keep refusing"
    );
}

/// zstd-sys 2.0.16 adds `-fmerge-all-constants` via `flag_if_supported`
/// on every translation unit (#856). The flag changes codegen, and Apple
/// clang preserves the enabled form in the resolved `-cc1` stream, so
/// both polarities are CapturedByProbe. The disabled form may
/// canonicalize to the default mode when the probe emits no extra token.
#[test]
fn zstd_sys_merge_all_constants_caches_issue_856() {
    for flag in ["-fmerge-all-constants", "-fno-merge-all-constants"] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            Some(FlagClass::CapturedByProbe),
            "{flag} must key through the resolved invocation"
        );
        let parsed =
            CcArgs::parse(&s(&["cc", "-c", "zstd.c", "-o", "zstd.o", flag, "-O0"])).unwrap();
        assert!(
            parsed.refuse_reasons(&[]).is_empty(),
            "zstd-sys compile with {flag} must cache: {:?}",
            parsed.refuse_reasons(&[])
        );
        assert!(
            cc_flags_need_resolved_invocation(&parsed),
            "{flag} must force the resolved invocation"
        );
    }
    // Adjacent gcc spelling stays unmodeled: `-fmerge-constants` is a
    // different knob and must not ride in on the stem list.
    assert_eq!(
        classify_cc_flag("-fmerge-constants", Dialect::Gnu),
        None,
        "-fmerge-constants is a different knob and must keep refusing"
    );
}

#[test]
fn llvm_bench_trapping_math_combo_no_longer_refuses() {
    // The first LLVM bench had a TU carrying `-fno-semantic-interposition
    // -ftrapping-math`; the interposition flag is modeled, but -ftrapping-math
    // kept the TU passing through. Both are now CapturedByProbe, so the combo
    // must classify clean (no unsupported-flag refusal).
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-O2",
        "-fno-semantic-interposition",
        "-ftrapping-math",
    ]);
    assert!(
        !descs.iter().any(|d| d.contains("unsupported flag")),
        "the LLVM -ftrapping-math combo must no longer refuse, got: {descs:?}"
    );
}

/// Gecko/Darwin baseline flags: codegen
/// knobs whose effect is captured by clang's `cc -###` resolved
/// invocation (which the cache key already hashes), so they're
/// cache-safe even though kache doesn't model them explicitly.
/// These were the inaugural `FlagClass::CapturedByProbe` rows in
/// `CC_FLAGS` (#137).
///
/// Each was previously refused as "unsupported flag" and forced
/// passthrough on Firefox builds — over 4,400 single-source
/// compiles per build, per the issue's evidence.
#[test]
fn classifier_accepts_gecko_darwin_baseline_flags() {
    for flag in &[
        "-mmacosx-version-min=10.15",
        "-mmacosx-version-min=11.0",
        "-pthread",
        "-fstack-protector-strong",
        "-fstrict-flex-arrays=1",
        "-fstrict-flex-arrays=3",
        "-fno-math-errno",
        "-fno-strict-aliasing",
        "-ffp-contract=off",
        "-ffp-contract=on",
        "-fno-omit-frame-pointer",
        "-funwind-tables",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", flag]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} should be classified (Gecko/Darwin baseline), got: {descs:?}"
        );
    }
}

/// `-fstack-clash-protection` is a pure codegen hardening flag (no
/// preprocessor or object-path effect), captured by clang's `cc -###`
/// resolved invocation like the other `-fstack-protector*` knobs.
/// Firefox enables it by default, so before #245 every C/C++ compile
/// refused — ~4,842 passthroughs in one build per the issue's evidence.
#[test]
fn classifier_accepts_stack_clash_protection() {
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-fstack-clash-protection",
    ]);
    assert!(
        !descs.iter().any(|d| d.contains("unsupported flag")),
        "-fstack-clash-protection should be classified (issue #245), got: {descs:?}"
    );
}
// ── #95: user-configurable cc flag allow-list ──────────────────

fn flags(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn cc_compiler_constructor_keeps_extra_allowlist_flags() {
    let expected = flags(&["-fsome-exotic-flag"]);
    let compiler = CcCompiler::with_extra_allowlist_flags(expected.clone());

    assert_eq!(compiler.extra_allowlist_flags, expected);
}

/// A flag the built-in table doesn't model normally refuses, but
/// listing it in `[cc] extra_allowlist_flags` makes it cacheable.
#[test]
fn user_allowed_flag_stops_refusing() {
    let args = &["cc", "-c", "foo.c", "-o", "foo.o", "-fsome-exotic-flag"];

    // Control: unconfigured → still refused.
    let refused = refuse_descriptions(args);
    assert!(
        refused.iter().any(|d| d.contains("unsupported flag")),
        "unconfigured exotic flag should refuse, got: {refused:?}"
    );

    // Configured → accepted (no unsupported-flag refusal).
    let allowed = refuse_descriptions_with_flags(args, &flags(&["-fsome-exotic-flag"]));
    assert!(
        !allowed.iter().any(|d| d.contains("unsupported flag")),
        "allow-listed flag should not refuse, got: {allowed:?}"
    );
}

/// The allow-list can only add to the hashable set — it must NOT
/// override a structural refusal like modules.
#[test]
fn user_allowed_flag_cannot_override_structural_refusal() {
    let args = &["cc", "-c", "foo.c", "-o", "foo.o", "-fmodules"];
    let descs = refuse_descriptions_with_flags(args, &flags(&["-fmodules"]));
    assert!(
        descs.iter().any(|d| d.contains("modules")),
        "modules must still refuse even when allow-listed, got: {descs:?}"
    );
}

/// Only flags actually present on the command line and unmodeled by
/// the built-in table are folded into the key (sorted + deduped).
#[test]
fn cc_extra_flags_for_key_selects_present_unmodeled_sorted() {
    let extra = flags(&["-fbravo", "-falpha", "-fPIC"]);

    // `-fbravo`/`-falpha` present + unmodeled → folded, sorted.
    // `-fPIC` is modeled by the built-in table → NOT folded here.
    // `-falpha` repeated → deduped. `-fcharlie` not configured → out.
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-fbravo",
        "-falpha",
        "-falpha",
        "-fPIC",
        "-fcharlie",
    ]))
    .unwrap();
    assert_eq!(
        cc_extra_flags_for_key(&parsed, &extra),
        vec!["-falpha", "-fbravo"]
    );

    // A configured-but-absent flag contributes nothing.
    let absent = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o"])).unwrap();
    assert!(cc_extra_flags_for_key(&absent, &extra).is_empty());

    // No config → nothing folded (key byte-identical to today).
    assert!(cc_extra_flags_for_key(&parsed, &[]).is_empty());
}

/// A representative Firefox-style C compile: pile the full
/// Gecko/Darwin baseline onto one `cc -c` invocation and assert
/// the classifier accepts it. This is the headline contract from
/// #114: this exact shape should *cache*, not passthrough.
#[test]
fn classifier_accepts_realistic_firefox_compile() {
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-O2",
        "-g",
        "-std=gnu11",
        "-mmacosx-version-min=10.15",
        "-pthread",
        "-fno-strict-aliasing",
        "-fno-math-errno",
        "-funwind-tables",
        "-fstack-protector-strong",
        "-fno-omit-frame-pointer",
        "-ffp-contract=off",
        "-fstrict-flex-arrays=1",
        // Mixed with already-allowed flags to confirm no cross-
        // contamination from the additions.
        "-Wall",
        "-Wno-unused-parameter",
        "-DMOZILLA_INTERNAL_API=1",
        "-I/some/include",
    ]);
    assert!(
        descs.is_empty(),
        "realistic Firefox compile should be fully cacheable, got: {descs:?}"
    );
}

/// Pin the boundary: variants OUTSIDE the listed set must still
/// passthrough — we are not opening `-fno-*` / `-fstack-protector*`
/// as wildcards.
#[test]
fn classifier_does_not_overreach_gecko_darwin_family() {
    // Lookalike that isn't the macOS deployment-target flag
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-mmacosx-min-version=10.15",
    ]);
    assert!(
        descs.iter().any(|d| d.contains("unsupported flag")),
        "-mmacosx-min-version=10.15 is NOT on the #114 list and must still refuse, got: {descs:?}"
    );
    // The stack-protector family is now classified (Firefox nightly
    // passed `-fno-stack-protector` through while only `-strong` was listed).
    for flag in &[
        "-fstack-protector",
        "-fstack-protector-all",
        "-fno-stack-protector",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", flag]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} is the stack-protector family and must classify, got: {descs:?}"
        );
    }
}

/// Firefox debug-info & clang argument-wrapper flags.
/// Each row was previously refused as
/// "unsupported flag" — 4,275 single-source compiles per Firefox
/// build, per the issue's evidence.
#[test]
fn classifier_accepts_firefox_debug_info_and_wrapper_flags() {
    for flag in &[
        "-gdwarf-4",
        "-gsimple-template-names",
        "-mllvm=-dwarf-linkage-names=Abstract",
        "--start-no-unused-arguments",
        "--end-no-unused-arguments",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", flag]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} should be classified (#117 baseline), got: {descs:?}"
        );
    }
}

/// cc-rs passes `-gdwarf-2` on every Apple target with debug info
/// enabled. Like `-gdwarf-4` it is
/// `CapturedByProbe`: the resolved `-###` cc1 line carries
/// `-dwarf-version=2`, so the probe keys it — and the probe is
/// REQUIRED (a driver whose `-###` doesn't resolve must fail closed).
#[test]
fn classifier_accepts_gdwarf2_issue_838() {
    let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", "-gdwarf-2"]);
    assert!(
        descs.is_empty(),
        "-gdwarf-2 should be classified (#838), got: {descs:?}"
    );
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", "-gdwarf-2"])).unwrap();
    assert!(
        cc_flags_need_resolved_invocation(&parsed),
        "-gdwarf-2 is probe-keyed and must force the resolved invocation"
    );
}

/// ring's Darwin build.rs adds `-gfull` so Apple dead stripping can
/// see used symbols. The flag changes DWARF
/// sections, so it must be `CapturedByProbe`: the resolved `-###`
/// tokens (`-debug-info-kind=standalone`, `-dwarf-version=N`) key
/// it, and a driver whose probe cannot establish the effect must
/// fail closed rather than under-key.
#[test]
fn classifier_accepts_gfull_issue_857() {
    assert_eq!(
        classify_cc_flag("-gfull", Dialect::Gnu),
        Some(FlagClass::CapturedByProbe),
        "-gfull must key through the resolved invocation"
    );
    let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", "-gfull"]);
    assert!(
        descs.is_empty(),
        "-gfull should be classified (#857), got: {descs:?}"
    );
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", "-gfull"])).unwrap();
    assert!(
        parsed.refuse_reasons(&[]).is_empty(),
        "ring Darwin compile with -gfull must cache: {:?}",
        parsed.refuse_reasons(&[])
    );
    assert!(
        cc_flags_need_resolved_invocation(&parsed),
        "-gfull is probe-keyed and must force the resolved invocation"
    );
}

/// The #857 row is exact on the observed Apple spelling. The other
/// Darwin dead-strip debug mode (`-gused`) and neighbouring `-g*`
/// lookalikes stay refused until a workload needs them.
#[test]
fn gfull_neighbours_still_refuse_issue_857() {
    for flag in ["-gused", "-gfuller", "-gfull-dwarf"] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            None,
            "{flag} is not modeled and must keep refusing"
        );
    }
}

/// The argument-wrapper pair must work *together* on one
/// invocation — that's the canonical clang usage shape
/// (`--start-no-unused-arguments … <flags> … --end-no-unused-arguments`).
/// Each flag classifies independently, but the test pins the
/// realistic usage and guards against a future refactor that
/// accidentally treats them as a region requiring special pairing.
#[test]
fn classifier_accepts_unused_arguments_wrapper_pair() {
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-O2",
        "--start-no-unused-arguments",
        "-Wno-unused-command-line-argument",
        "--end-no-unused-arguments",
    ]);
    assert!(
        descs.is_empty(),
        "wrapped pair should be fully cacheable, got: {descs:?}"
    );
}

/// Pin the boundary on #117's additions: adjacent variants must
/// still passthrough so unsupported codegen flags don't slip in
/// under the new rows.
#[test]
fn classifier_does_not_overreach_117_additions() {
    for flag in &[
        // DWARF version variants beyond the exactly-listed 2 (#838)
        // and 4 (#117)
        "-gdwarf-3",
        "-gdwarf-5",
        "-gdwarf",
        // Other -g* options (already documented as out-of-set)
        "-gz=zstd",
        // -mllvm wildcards must stay refused. The exact-string row
        // for `-mllvm=-dwarf-linkage-names=Abstract` does NOT open
        // `-mllvm=*` as a prefix; that's deliberate (per the issue's
        // out-of-scope note).
        "-mllvm=-some-other-flag",
        "-mllvm=-inline-threshold=1000",
        // Lookalike wrapper flags
        "--start-no-unused",
        "--no-unused-arguments",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", flag]);
        assert!(
            descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} is NOT on the #117 list and must still refuse, got: {descs:?}"
        );
    }
}

/// C++ ABI / RTTI / exception flags.
/// Each row affects the resulting object materially, and clang's
/// `cc -###` resolved tokens differentiate them — RTTI on vs off,
/// exceptions on vs off, and `-stdlib=libc++` vs `libstdc++` all
/// produce distinct keys via the probe.
#[test]
fn classifier_accepts_cpp_abi_rtti_exception_flags() {
    for flag in &[
        "-stdlib=libc++",
        "-stdlib=libstdc++",
        "-fno-exceptions",
        "-fexceptions",
        "-fno-rtti",
        "-frtti",
        "-fno-sized-deallocation",
        "-fno-aligned-new",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.cpp", "-o", "foo.o", flag]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} should be classified (#116 baseline), got: {descs:?}"
        );
    }
}

#[test]
fn classifier_accepts_aligned_new_modes() {
    let compile = ["cc", "-c", "foo.cpp", "-o", "foo.o"];
    assert!(refuse_descriptions(&compile).is_empty());
    for flag in ["-faligned-new", "-fno-aligned-new"] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.cpp", "-o", "foo.o", flag]);
        assert!(descs.is_empty(), "{flag} must not refuse: {descs:?}");
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            Some(FlagClass::CapturedByProbe),
            "{flag} must be included in the resolved-invocation key"
        );
    }
}

/// Build-system path-remapping flags must NOT refuse: a build enabling its
/// own `-f*-prefix-map` (e.g. Firefox `--enable-path-remapping`) otherwise
/// silently disabled all cc caching. They are `CapturedByProbe`, so the
/// resolved-token hash keys them (and per-checkout `from` paths normalize
/// through the cc prefix maps).
#[test]
fn classifier_accepts_path_prefix_map_flags() {
    for flag in &[
        "-ffile-prefix-map=/build/clone-a/=/topsrcdir/",
        "-fdebug-prefix-map=/build/clone-a/obj=/topobjdir/",
        "-fmacro-prefix-map=/build/clone-a/=/topsrcdir/",
        "-fdebug-prefix-map=/Applications/Xcode.app/.../SDK=/sysroot/",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.cpp", "-o", "foo.o", flag]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} should be classified (path-remap), got: {descs:?}"
        );
    }
}

#[test]
fn prefix_map_normalization_keeps_targets_and_unrelated_sources_literal() {
    let maps = [CcPrefixMap { from: "/checkout/one".into(), to: CC_ROOT_SENTINEL.into() }];
    let normalize = |token: &str, previous| normalize_resolved_cc_token(token, previous, &maps);
    for flag in ["-ffile-prefix-map", "-fdebug-prefix-map", "-fmacro-prefix-map", "-fcoverage-prefix-map", "-fprofile-prefix-map"] {
        let first = normalize(&format!("{flag}=/checkout/one=/x"), None);
        assert_eq!(first, format!("{flag}={CC_ROOT_SENTINEL}=/x").as_bytes());
        assert_ne!(first, normalize(&format!("{flag}=/checkout/one=/y"), None));
        assert_ne!(first, normalize(&format!("{flag}=/unrelated=/x"), None));
        assert_eq!(normalize(&format!("{flag}=/checkout/one=/checkout/one"), None), format!("{flag}={CC_ROOT_SENTINEL}=/checkout/one").as_bytes());
        assert_eq!(normalize("/checkout/one=/x", Some(flag)), format!("{CC_ROOT_SENTINEL}=/x").as_bytes());
        assert_eq!(normalize("/checkout/one=/checkout/one", Some(flag)), format!("{CC_ROOT_SENTINEL}=/checkout/one").as_bytes());
        assert_eq!(normalize(&format!("{flag}=malformed"), None), format!("{flag}=malformed").as_bytes());
    }
    let other_maps = [CcPrefixMap { from: "/checkout/two".into(), to: CC_ROOT_SENTINEL.into() }];
    assert_eq!(normalize("-ffile-prefix-map=/checkout/one=/x", None), normalize_resolved_cc_token("-ffile-prefix-map=/checkout/two=/x", None, &other_maps));
    assert_eq!(normalize("-other=/checkout/one", None), format!("-other={CC_ROOT_SENTINEL}").as_bytes());
}

/// Issue #644: aws-lc-sys forwards its debug-prefix map to GNU as rather
/// than cc1. The exact assembler sub-option is raw-keyed so it caches
/// without pretending the cc1-only probe captured it.
#[test]
fn flag_classification_summary_records_raw_keyed_issue_644() {
    let mut summary = FlagClassificationSummary::default();
    summary.record(Some(FlagClass::RawKeyed));
    assert_eq!(summary.raw_keyed, 1);
}

/// Review finding #2: `-Werror` / `-Wno-error` / `-pedantic-errors`
/// escalate warnings into hard errors — they change whether the compile
/// SUCCEEDS even though a successful compile's object bytes are
/// unchanged. Since hits replay success, they must be folded into the
/// key (RawKeyed), not silently dropped like the diagnostics-only
/// warning flags.
#[test]
fn outcome_gates_are_raw_keyed() {
    for flag in &[
        "-Werror",
        "-Werror=unused-variable",
        "-Wno-error",
        "-Wno-error=unused-variable",
        "-pedantic-errors",
        // Dashed legacy alias for `-Werror=implicit-function-declaration`,
        // still accepted by GCC and clang: same outcome effect, so it must
        // not slip through to the diagnostics-only `-W*` row below it.
        "-Werror-implicit-function-declaration",
        "-Wno-error-implicit-function-declaration",
    ] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            Some(FlagClass::RawKeyed),
            "{flag} is an outcome gate and must be keyed directly"
        );
        let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", flag])).unwrap();
        assert!(
            parsed.refuse_reasons(&[]).is_empty(),
            "{flag} should be cacheable: {:?}",
            parsed.refuse_reasons(&[])
        );
    }
    // Distinct gate combinations must produce distinct raw-key folds:
    // an entry stored under `-Wno-error=foo` must not serve green to a
    // `-Werror` build that `foo` should have failed.
    let parse = |args: &[&str]| cc_raw_flags_for_key(&CcArgs::parse(&s(args)).unwrap(), &[]);
    let plain = parse(&["cc", "-c", "foo.c", "-o", "foo.o"]);
    let err = parse(&["cc", "-c", "foo.c", "-o", "foo.o", "-Werror"]);
    let no_err = parse(&["cc", "-c", "foo.c", "-o", "foo.o", "-Wno-error=foo"]);
    let both = parse(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-Werror",
        "-Wno-error=foo",
    ]);
    assert_ne!(plain, err, "-Werror must change the keyed flags");
    assert_ne!(err, both, "-Wno-error must distinguish from bare -Werror");
    assert_ne!(no_err, both);
}

/// Issue #823: `-mabi=` selects the target ABI, so it must be keyed.
/// It refused before, which is why a cross-compiled C TU never cached;
/// it now folds verbatim, and each ABI keys distinctly.
#[test]
fn mabi_is_raw_keyed_and_cacheable_issue_823() {
    for flag in &[
        "-mabi=lp64d", // riscv64 hard-float — the issue #823 invocation
        "-mabi=lp64",  // riscv64 soft-float: a different object
        "-mabi=ilp32",
        "-mabi=sysv", // x86-64
        "-mabi=ms",
        "-mabi=aapcs-linux", // arm
        // The rest of the class the `cc` crate injects for cross targets:
        "-mfloat-abi=hard",
        "-mfloat-abi=softfp",
        "-mfloat-abi=soft",
        "-mfpu=vfpv3-d16", // cc-rs armv7-eabihf default
        "-mfpu=neon",
        "-mfpu=vfp",
        "-mfpu=crypto-neon-fp-armv8",
        "-mthumb",
        "-marm",
        "-mcmodel=medany", // riscv firmware/kernel staple
        "-mcmodel=large",
    ] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            Some(FlagClass::RawKeyed),
            "{flag} selects the ABI and must be folded into the key verbatim"
        );
        let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", flag])).unwrap();
        assert!(
            parsed.refuse_reasons(&[]).is_empty(),
            "{flag} should be cacheable: {:?}",
            parsed.refuse_reasons(&[])
        );
    }
    // Distinct ABIs must fold to distinct raw keys: serving an lp64d
    // object to an lp64 build is a broken binary, not a missed hit.
    let raw = |abi: &str| {
        cc_raw_flags_for_key(
            &CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", abi])).unwrap(),
            &[],
        )
    };
    let plain = cc_raw_flags_for_key(
        &CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o"])).unwrap(),
        &[],
    );
    assert_ne!(raw("-mabi=lp64d"), raw("-mabi=lp64"));
    assert_ne!(raw("-mabi=sysv"), raw("-mabi=ms"));
    assert_ne!(plain, raw("-mabi=lp64d"), "an ABI gate must move the key");
    assert_ne!(raw("-mfloat-abi=hard"), raw("-mfloat-abi=soft"));
    assert_ne!(raw("-mfpu=neon"), raw("-mfpu=vfpv3-d16"));
    assert_ne!(raw("-mthumb"), raw("-marm"));
    assert_ne!(raw("-mcmodel=medany"), raw("-mcmodel=medlow"));
    // Conflicting occurrences are last-one-wins for the compiler, so the
    // fold must preserve argv ORDER (and duplicates): `-mthumb -marm`
    // ends in ARM state, the reverse in Thumb state.
    let raw2 = |a: &str, b: &str| {
        cc_raw_flags_for_key(
            &CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", a, b])).unwrap(),
            &[],
        )
    };
    assert_ne!(
        raw2("-mthumb", "-marm"),
        raw2("-marm", "-mthumb"),
        "conflicting ISA-state flags are last-one-wins; order must key"
    );
    assert_ne!(raw("-mthumb"), raw("-mno-thumb"));
}

/// Issue #826: remaining closed-set `-m` flags, keyed verbatim. Host-relative
/// values (`native`, `auto`) stay refused, matching `-mfpu=auto`.
#[test]
fn closed_set_m_flags_are_raw_keyed_issue_826() {
    for flag in &[
        "-mfpmath=sse",
        "-mfpmath=387",
        "-mfpmath=both",
        "-mtls-dialect=gnu",
        "-mtls-dialect=gnu2",
        "-mtls-dialect=trad",
        "-mbranch-protection=none",
        "-mbranch-protection=standard",
        "-mbranch-protection=pac-ret",
        "-mbranch-protection=pac-ret+bti",
        "-mbranch-protection=bti",
        "-mgeneral-regs-only",
        "-mstack-protector-guard=tls",
        "-mstack-protector-guard=global",
        "-mstack-protector-guard=sysreg",
        "-mstack-protector-guard-offset=0",
        "-mstack-protector-guard-reg=sp_el0",
    ] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            Some(FlagClass::RawKeyed),
            "{flag} is a closed-set -m flag and must fold verbatim"
        );
        let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", flag])).unwrap();
        assert!(
            parsed.refuse_reasons(&[]).is_empty(),
            "{flag} should be cacheable: {:?}",
            parsed.refuse_reasons(&[])
        );
    }
    let raw = |flag: &str| {
        cc_raw_flags_for_key(
            &CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", flag])).unwrap(),
            &[],
        )
    };
    assert_ne!(raw("-mfpmath=sse"), raw("-mfpmath=387"));
    assert_ne!(raw("-mtls-dialect=gnu"), raw("-mtls-dialect=gnu2"));
    assert_ne!(
        raw("-mbranch-protection=none"),
        raw("-mbranch-protection=standard")
    );
    assert_ne!(
        raw("-mstack-protector-guard=tls"),
        raw("-mstack-protector-guard=global")
    );
    for flag in &[
        "-mfpmath=native",
        "-mfpmath=auto",
        "-mtls-dialect=native",
        "-mbranch-protection=native",
        "-mbranch-protection=auto",
        "-mstack-protector-guard=native",
        "-mtune=native",
        "-mfpu=auto",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", flag]);
        assert!(
            descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} is host-relative and must still refuse, got: {descs:?}"
        );
    }
}

#[test]
fn cc_link_probe_is_windows_aware_for_gnu_not_clang_cl() {
    assert!(CcCompiler::cc_link_probe_is_windows_aware(ToolFamily::Gnu));
    assert!(CcCompiler::cc_link_probe_is_windows_aware(
        ToolFamily::Clang
    ));
    assert!(!CcCompiler::cc_link_probe_is_windows_aware(
        ToolFamily::ClangCl
    ));
}

#[test]
fn discover_cc_link_sidecars_finds_a_map_next_to_the_binary() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("prog");
    let map = dir.path().join("prog.map");
    fs::write(&bin, b"elf").unwrap();
    fs::write(&map, b"map").unwrap();
    let sidecars = discover_cc_link_sidecars(&bin);
    assert!(
        sidecars.iter().any(|a| a.path == map),
        "a sibling .map must be discovered, got {sidecars:?}"
    );

    let object = dir.path().join("unit.o");
    fs::write(&object, b"obj").unwrap();
    fs::write(dir.path().join("unit.map"), b"map").unwrap();
    let compile =
        CcArgs::parse(&s(&["cc", "-c", "unit.c", "-o", object.to_str().unwrap()])).unwrap();
    let compile_arts = discover_cc_output_artifacts(&compile);
    assert!(
        compile_arts
            .outputs()
            .iter()
            .all(|a| a.path.extension().and_then(|e| e.to_str()) != Some("map")),
        "compile mode must not pick up link sidecars: {:?}",
        compile_arts
            .outputs()
            .iter()
            .map(|a| &a.path)
            .collect::<Vec<_>>()
    );
    let link = CcArgs::parse(&s(&[
        "cc",
        object.to_str().unwrap(),
        "-o",
        bin.to_str().unwrap(),
    ]))
    .unwrap();
    let link_arts = discover_cc_output_artifacts(&link);
    assert!(
        link_arts.outputs().iter().any(|a| a.path == map),
        "link mode must include the sibling map, got {:?}",
        link_arts
            .outputs()
            .iter()
            .map(|a| &a.path)
            .collect::<Vec<_>>()
    );
}

#[test]
fn compile_output_role_survives_arbitrary_filename_extensions() {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "unit.wasm",
        "unit.o",
        "unit.obj",
        "unit.d",
        "unit.i",
        "unit.bin",
        "unit",
    ] {
        let output = dir.path().join(name);
        fs::write(&output, b"object bytes").unwrap();
        let parsed = CcArgs::parse(&s(&[
            "clang",
            "-c",
            "unit.c",
            "-o",
            output.to_str().unwrap(),
        ]))
        .unwrap();
        let artifacts = discover_cc_output_artifacts(&parsed);
        assert_eq!(artifacts.outputs().len(), 1);
        assert_eq!(artifacts.outputs()[0].path, output);
        assert_eq!(artifacts.outputs()[0].kind, ArtifactKind::Object);
        assert_eq!(artifacts.outputs()[0].store_name, "__kache_cc_object.o");
        assert_eq!(
            classify_by_filename(&artifacts.outputs()[0].store_name),
            ArtifactKind::Object
        );
    }
    let wasm = dir.path().join("linked.wasm");
    fs::write(&wasm, b"linked wasm").unwrap();
    let link = CcArgs::parse(&s(&["clang", "unit.o", "-o", wasm.to_str().unwrap()])).unwrap();
    let artifacts = discover_cc_output_artifacts(&link);
    assert_eq!(artifacts.outputs()[0].kind, ArtifactKind::WasmModule);
    assert_eq!(artifacts.outputs()[0].store_name, "linked.wasm");
    let preprocess =
        CcArgs::parse(&s(&["clang", "-E", "unit.c", "-o", wasm.to_str().unwrap()])).unwrap();
    assert_eq!(
        discover_cc_output_artifacts(&preprocess).outputs()[0].store_name,
        "linked.wasm"
    );
}

#[test]
fn compiler_parse_captures_configured_depinfo_roots() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_string_lossy().into_owned();
    let compiler = CcCompiler::new().with_base_dirs(vec![root.clone()]);
    let parsed = compiler
        .parse(&s(&["clang", "-c", "generated.c", "-MD"]))
        .unwrap();
    assert!(
        parsed
            .depinfo_roots
            .iter()
            .any(|(path, sentinel, _)| path == Path::new(&root)
                && sentinel == "__kache_base_dir_0__/")
    );
    assert!(
        CcArgs::parse(&s(&["clang", "-c", "generated.c", "-MD"]))
            .unwrap()
            .depinfo_roots
            .is_empty()
    );
}

#[test]
fn discover_cc_link_sidecars_names_a_dsym_dir_as_dsym_tar() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("prog");
    fs::write(&bin, b"elf").unwrap();
    let dsym = dir.path().join("prog.dSYM");
    fs::create_dir_all(dsym.join("Contents/Resources/DWARF")).unwrap();
    fs::write(dsym.join("Contents/Resources/DWARF/prog"), b"dwarf").unwrap();

    let sidecars = discover_cc_link_sidecars(&bin);
    let bundle = sidecars
        .iter()
        .find(|a| a.kind == ArtifactKind::DebugBundle)
        .expect("a sibling .dSYM directory must be discovered");
    assert_eq!(bundle.path, dsym);
    assert_eq!(
        bundle.store_name, "prog.dsym.tar",
        "unpack_debug_bundle requires a .dsym.tar store name, got {}",
        bundle.store_name
    );
}

/// The exact `ring` invocation from issue #823. Every flag in it has to
/// be modeled for the TU to cache at all; `-mabi=lp64d` was the one that
/// refused, so this pins the whole argv rather than the flag alone.
#[test]
fn ring_cross_compile_invocation_is_cacheable_issue_823() {
    let argv = s(&[
        "cc",
        "-O0",
        "-ffunction-sections",
        "-fdata-sections",
        "-fPIC",
        "-g",
        "-gdwarf-4",
        "-fno-omit-frame-pointer",
        "-march=rv64gc",
        "-mabi=lp64d",
        "-I",
        "/cargo/registry/ring-0.17.14/include",
        "-I",
        "/cargo/registry/ring-0.17.14/pregenerated",
        "-Wall",
        "-Wextra",
        "-fvisibility=hidden",
        "-std=c1x",
        "-Wbad-function-cast",
        "-Wcast-align",
        "-Wcast-qual",
        "-Wconversion",
        "-Wmissing-field-initializers",
        "-Wmissing-include-dirs",
        "-Wnested-externs",
        "-Wredundant-decls",
        "-Wshadow",
        "-Wsign-compare",
        "-Wsign-conversion",
        "-Wstrict-prototypes",
        "-Wundef",
        "-Wuninitialized",
        "-g3",
        "-DNDEBUG",
        "-o",
        "/build/out/25ac62e5b3c53843-curve25519.o",
        "-c",
        "/cargo/registry/ring-0.17.14/crypto/curve25519/curve25519.c",
    ]);
    let parsed = CcArgs::parse(&argv).unwrap();
    assert!(
        parsed.refuse_reasons(&[]).is_empty(),
        "the #823 invocation must cache: {:?}",
        parsed.refuse_reasons(&[])
    );
    // `-march=` is probe-captured, so this argv must resolve `-###`
    // before it can key — the ABI fold does not replace that.
    assert!(cc_flags_need_resolved_invocation(&parsed));
}

/// The flags the `cc` crate injects on its own for
/// `armv7-unknown-linux-gnueabihf` (cc-rs `lib.rs`: `-march=armv7-a
/// -mfpu=vfpv3-d16 -mfloat-abi=hard`), plus `-mthumb` for the thumbv7
/// variants. No hand-written build file mentions these — refusing any
/// one of them silently uncaches every arm cross build.
#[test]
fn cc_rs_armv7_injected_flags_are_cacheable_issue_823() {
    let argv = s(&[
        "arm-linux-gnueabihf-gcc",
        "-O2",
        "-ffunction-sections",
        "-fdata-sections",
        "-fPIC",
        "-march=armv7-a",
        "-mthumb",
        "-mfpu=vfpv3-d16",
        "-mfloat-abi=hard",
        "-o",
        "/build/out/foo.o",
        "-c",
        "foo.c",
    ]);
    let parsed = CcArgs::parse(&argv).unwrap();
    assert!(
        parsed.refuse_reasons(&[]).is_empty(),
        "the cc-rs armv7 invocation must cache: {:?}",
        parsed.refuse_reasons(&[])
    );
    assert!(cc_flags_need_resolved_invocation(&parsed));
}

#[test]
fn host_relative_m_knobs_still_refuse_issue_823() {
    for flag in &["-mtune=native", "-mtune=skylake", "-mfpu=auto"] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            None,
            "{flag} is not modeled and must keep refusing"
        );
    }
}

#[test]
fn wa_debug_prefix_map_is_raw_keyed_issue_644() {
    for flag in &[
        "-Wa,--debug-prefix-map=/home/runner/.cargo/registry/src/index.crates.io-hash/aws-lc-sys-0.43.0=",
        "-Wa,--debug-prefix-map=/build/aws-lc-sys-0.44.1=/vendor/aws-lc",
    ] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            Some(FlagClass::RawKeyed),
            "{flag} should be keyed directly"
        );
        let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.S", "-o", "foo.o", flag])).unwrap();
        assert!(
            parsed.refuse_reasons(&[]).is_empty(),
            "{flag} should be cacheable: {:?}",
            parsed.refuse_reasons(&[])
        );
        assert!(
            !cc_flags_need_resolved_invocation(&parsed),
            "raw-keyed assembler flags must not depend on a cc1 probe"
        );
    }
}

#[test]
fn wa_debug_prefix_map_normalizes_only_from_issue_644() {
    let maps_a = vec![CcPrefixMap {
        from: "/work/clone-a".to_string(),
        to: CC_ROOT_SENTINEL.to_string(),
    }];
    let maps_b = vec![CcPrefixMap {
        from: "/work/clone-b".to_string(),
        to: CC_ROOT_SENTINEL.to_string(),
    }];
    let parse =
        |flag: &str| CcArgs::parse(&s(&["cc", "-c", "foo.S", "-o", "foo.o", flag])).unwrap();

    let a = cc_raw_flags_for_key(
        &parse("-Wa,--debug-prefix-map=/work/clone-a/vendor/aws-lc="),
        &maps_a,
    );
    let b = cc_raw_flags_for_key(
        &parse("-Wa,--debug-prefix-map=/work/clone-b/vendor/aws-lc="),
        &maps_b,
    );
    assert_eq!(a, b, "relocated OLD paths should normalize identically");
    assert_eq!(
        String::from_utf8(a[0].clone()).unwrap(),
        format!("-Wa,--debug-prefix-map={CC_ROOT_SENTINEL}/vendor/aws-lc=")
    );

    let target_a = cc_raw_flags_for_key(
        &parse("-Wa,--debug-prefix-map=/work/clone-a/vendor/aws-lc=/mapped-a"),
        &maps_a,
    );
    let target_b = cc_raw_flags_for_key(
        &parse("-Wa,--debug-prefix-map=/work/clone-a/vendor/aws-lc=/mapped-b"),
        &maps_a,
    );
    assert_ne!(
        target_a, target_b,
        "NEW is object material and must stay keyed"
    );
    assert!(
        String::from_utf8(target_a[0].clone())
            .unwrap()
            .ends_with("=/mapped-a"),
        "NEW must remain verbatim"
    );

    let ordered = CcArgs::parse(&s(&[
        "cc",
        "-c",
        "foo.S",
        "-o",
        "foo.o",
        "-Wa,--debug-prefix-map=/work/clone-a/vendor/aws-lc=/first",
        "-Wa,--debug-prefix-map=/work/clone-a/vendor/aws-lc=/second",
    ]))
    .unwrap();
    assert_eq!(
        cc_raw_flags_for_key(&ordered, &maps_a),
        vec![
            format!("-Wa,--debug-prefix-map={CC_ROOT_SENTINEL}/vendor/aws-lc=/first").into_bytes(),
            format!("-Wa,--debug-prefix-map={CC_ROOT_SENTINEL}/vendor/aws-lc=/second").into_bytes(),
        ],
        "raw-keyed flags must preserve argv order"
    );
}

#[test]
fn wa_debug_prefix_map_does_not_open_other_assembler_flags_issue_644() {
    for flag in &[
        "-Wa,--debug-prefix-map",
        "-Wa,--debug-prefix-map=/from-only",
        "-Wa,--debug-prefix-map-extra=/from=/to",
        "-Wa,--debug-prefix-map=/from=/to,--fatal-warnings",
        "-Wa,--something-else",
    ] {
        assert_eq!(classify_cc_flag(flag, Dialect::Gnu), None, "{flag}");
        let descs = refuse_descriptions(&["cc", "-c", "foo.S", "-o", "foo.o", flag]);
        assert!(
            descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} must remain unsupported, got: {descs:?}"
        );
    }
}

/// The raw-keyed classification is load-bearing: two assembler maps that
/// produce identical preprocessor/probe output must still produce distinct
/// artifact keys when their object-material NEW values differ.
#[cfg(unix)]
#[test]
fn wa_debug_prefix_map_changes_cache_key_issue_644() {
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    // A checked-in executable avoids ETXTBSY when another test forks
    // while a runtime-created script is still open for writing.
    let fake_cc =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_cc_constant_output.sh");
    let source = temp.path().join("unit.S");
    fs::write(&source, "/* fake compiler ignores this */\n").unwrap();
    let output = temp.path().join("unit.o");

    let compiler = CcCompiler::new();
    let parse = |target: &str| {
        compiler
            .parse(&[
                fake_cc.to_string_lossy().into_owned(),
                "-c".to_string(),
                source.to_string_lossy().into_owned(),
                "-o".to_string(),
                output.to_string_lossy().into_owned(),
                format!("-Wa,--debug-prefix-map=/source={target}"),
            ])
            .unwrap()
    };
    let cache = temp.path().join("cache");
    let file_hasher = crate::cache_key::FileHasher::new();
    let path_normalizer = crate::path_normalizer::PathNormalizer::empty();
    let ctx = KeyCtx {
        invocation_env: &crate::invocation::InvocationEnv::capture(),
        file_hasher: &file_hasher,
        path_normalizer: &path_normalizer,
        cache_dir: &cache,
        key_salt: None,
        key_env_vars: &[],
        extra_inputs_digest: None,
        build_script_inputs_digest: None,
    };

    let key_a = compiler.key_for_test(&parse("/mapped-a"), &ctx);
    let key_b = compiler.key_for_test(&parse("/mapped-b"), &ctx);
    assert_ne!(key_a, key_b, "different NEW values must not collide");
}

/// A realistic Firefox-style C++ compile: pile the full #116
/// baseline plus already-allowed flags onto one `cc -c` invocation
/// and assert the classifier accepts it as fully cacheable.
#[test]
fn classifier_accepts_realistic_firefox_cpp_compile() {
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.cpp",
        "-o",
        "foo.o",
        "-O2",
        "-g",
        "-std=gnu++17",
        "-stdlib=libc++",
        "-fno-exceptions",
        "-fno-rtti",
        "-fno-sized-deallocation",
        "-fno-aligned-new",
        // Mixed with previously-allowed Gecko/Darwin baseline flags
        // (#114) to confirm no cross-contamination between
        // additions.
        "-mmacosx-version-min=10.15",
        "-fno-strict-aliasing",
        "-fstack-protector-strong",
        "-Wall",
        "-DMOZILLA_INTERNAL_API=1",
    ]);
    assert!(
        descs.is_empty(),
        "realistic Firefox C++ compile should be fully cacheable, got: {descs:?}"
    );
}

/// Pin the boundary on #116: adjacent forms / lookalikes must
/// still refuse so unmodeled codegen flags don't slip past via
/// the new rows.
#[test]
fn classifier_does_not_overreach_116_additions() {
    for flag in &[
        // Lookalikes and non-boolean spellings still refuse.
        "-faligned-new=32",
        "-fsized-deallocation",
        // `-stdlib=` lookalike that isn't actually the C++ stdlib
        // selector.
        "-fstdlib=libc++",
        // `-fno-rt*`/`-fno-ex*` near-matches that aren't on the list.
        "-fno-rt",
        "-fno-rttis",
        "-fexception",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.cpp", "-o", "foo.o", flag]);
        assert!(
            descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} is NOT on the #116 list and must still refuse, got: {descs:?}"
        );
    }
}

/// ELF symbol-visibility defaults (Firefox bench evidence, post-#146).
/// Both flags must classify so the warm Firefox build's largest
/// passthrough bucket (2987 events) becomes cacheable.
#[test]
fn classifier_accepts_visibility_flags() {
    for flag in &["-fvisibility=hidden", "-fvisibility-inlines-hidden"] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.cpp", "-o", "foo.o", flag]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} should classify (visibility cluster), got: {descs:?}"
        );
    }
}

/// Pin the boundary on the visibility cluster: only the two exact
/// values Firefox uses are accepted. Other `-fvisibility=` modes
/// and the negative form of `-fvisibility-inlines-hidden` must
/// still refuse so unmodeled visibility codegen can't slip past.
#[test]
fn classifier_does_not_overreach_visibility_additions() {
    for flag in &[
        // Other -fvisibility= values aren't listed (Exact, not Prefix).
        "-fvisibility=default",
        "-fvisibility=protected",
        "-fvisibility=internal",
        // Bare / lookalikes / typos.
        "-fvisibility",
        "-fvisible=hidden",
        // Negative form of the inlines flag — different codegen.
        "-fno-visibility-inlines-hidden",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.cpp", "-o", "foo.o", flag]);
        assert!(
            descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} is NOT on the visibility list and must still refuse, got: {descs:?}"
        );
    }
}

/// Target / arch / WASM / ObjC / section flags.
/// Each row affects the resulting object
/// materially; clang's `cc -###` resolves each into the `-cc1`
/// token stream so the cache key differentiates per-value.
#[test]
fn classifier_accepts_target_arch_objc_flags() {
    for flag in &[
        // Sticky --target= for several real triples Firefox uses
        "--target=arm64-apple-macosx",
        "--target=wasm32-wasi",
        "--target=aarch64-linux-gnu",
        // Separate-arg form
        "-target",
        // -march= family — native + specific microarchs
        "-march=native",
        "-march=armv8-a",
        "-march=armv8.2-a+dotprod",
        "-march=armv8.2-a+i8mm",
        // WASM SIMD
        "-msimd128",
        // x86 width / SIMD feature flags from issue #375
        "-m64",
        "-m32",
        "-msse2",
        "-msse4.1",
        "-msse4.2",
        "-mavx2",
        // Section layout
        "-ffunction-sections",
        "-fdata-sections",
        // Assembler passthrough (specific value, not wildcard)
        "-Wa,--noexecstack",
        // Language override forms
        "-x",
        "-xc",
        "-xc++",
        "-xobjective-c",
        "-xobjective-c++",
        // ObjC codegen modes
        "-fobjc-exceptions",
        "-fobjc-arc",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", flag]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} should be classified (#115 baseline), got: {descs:?}"
        );
    }
}

/// A realistic Firefox-style cross-compile invocation:
/// `cc -c foo.c -O2 -g --target=wasm32-wasi -msimd128 …` (the
/// WASM bundling pipeline) plus previously-allowed flags.
/// Headline contract from #115's acceptance criteria — "tests
/// cover wasm target flags".
#[test]
fn classifier_accepts_realistic_firefox_wasm_compile() {
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-O2",
        "-g",
        "-std=gnu11",
        "--target=wasm32-wasi",
        "-msimd128",
        "-ffunction-sections",
        "-fdata-sections",
        "-fno-strict-aliasing",
        "-Wa,--noexecstack",
        "-Wall",
        "-DMOZILLA_BUILD=1",
    ]);
    assert!(
        descs.is_empty(),
        "realistic Firefox WASM compile should be fully cacheable, got: {descs:?}"
    );
}

/// Realistic ObjC++ Firefox compile — the language override goes
/// through, the ObjC-specific codegen flags go through. Pins
/// #115's third acceptance criterion ("ObjC/ObjC++ language mode
/// flags").
#[test]
fn classifier_accepts_realistic_firefox_objc_compile() {
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.mm",
        "-o",
        "foo.o",
        "-O2",
        "-g",
        "-xobjective-c++",
        "-fobjc-arc",
        "-fobjc-exceptions",
        "-fno-exceptions",
        "-fno-rtti",
        "-stdlib=libc++",
        "-mmacosx-version-min=11.0",
        "-march=armv8-a",
    ]);
    assert!(
        descs.is_empty(),
        "realistic Firefox ObjC++ compile should be fully cacheable, got: {descs:?}"
    );
}

/// Pin the boundary on #115: adjacent / unmodeled forms must
/// still refuse so wildcards stay scoped to what #115 actually
/// covers.
#[test]
fn classifier_does_not_overreach_115_additions() {
    for flag in &[
        // `-Wa,*` wildcard is NOT opened — only the specific
        // `--noexecstack` value is. Other assembler passthroughs
        // refuse.
        "-Wa,-mfp",
        "-Wa,--something-else",
        // Other sticky `-x` variants still need explicit rows.
        "-xassembler-with-cpp",
        "-xnone",
        // ObjC variants not on the list
        "-fno-objc-arc",
        "-fobjc-weak",
        // (-fno-function-sections / -fno-data-sections are now modeled via
        // the codegen-knob stem list, both polarities — no longer here.)
        // `-m`-shaped flags that are NOT x86 ISA features — value-takers
        // and tuning knobs the SIMD regex must NOT swallow.
        "-mtune=skylake",
        // (`-mfpmath=sse` moved to the modeled #826 class; `-mfpu=auto`
        // resolves inside cc1 so its text is not the object.)
        "-mfpu=auto",
    ] {
        let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", flag]);
        assert!(
            descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} is NOT on the #115 list and must still refuse, got: {descs:?}"
        );
    }
}

#[test]
fn refuse_reason_names_the_rejected_flags() {
    // The refusal must report *which* flags blocked caching — that
    // visibility is what makes "add support over time" actionable.
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-mtune=skylake",
        "-fsanitize-coverage=trace-loads",
    ]);
    let detail = descs
        .iter()
        .find(|d| d.contains("unsupported flag"))
        .expect("expected an unsupported-flag refuse reason");
    assert!(
        detail.contains("-mtune=skylake"),
        "reason should name the flag: {detail}"
    );
    assert!(
        detail.contains("-fsanitize-coverage=trace-loads"),
        "reason should name every rejected flag: {detail}"
    );
}

#[test]
fn classifier_accepts_parser_handled_and_preprocessor_only_flags() {
    for (flag, expected) in [
        ("-c", FlagClass::ParserHandled),
        ("-E", FlagClass::ParserHandled),
        ("-S", FlagClass::ParserHandled),
        ("-P", FlagClass::NoObjectEffect),
        ("-xc", FlagClass::CapturedByProbe),
        ("-xc++", FlagClass::CapturedByProbe),
        ("-xobjective-c", FlagClass::CapturedByProbe),
    ] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Gnu),
            Some(expected),
            "{flag} should have the expected class"
        );
    }
}

#[test]
fn cc_arg_spec_for_token_filters_by_dialect() {
    // `-MT` is a dep-target parse row tagged Gnu-only (Layer 0). It
    // must resolve under Gnu but NOT under Cl — otherwise a future cl
    // row for an overlapping spelling would be shadowed by the gnu
    // row (the Layer 2 prerequisite).
    assert!(cc_arg_spec_for_token("-MT", Dialect::Gnu).is_some());
    assert!(cc_arg_spec_for_token("-MT", Dialect::Cl).is_none());
    // A dialect-less row (`-o`) resolves under both.
    assert!(cc_arg_spec_for_token("-o", Dialect::Gnu).is_some());
    assert!(cc_arg_spec_for_token("-o", Dialect::Cl).is_some());
}

#[test]
fn arg_analysis_exposes_bucket_and_normalized_value_form() {
    let language = analyze_cc_arg("-xc++", Dialect::Gnu);
    assert_eq!(language.class, Some(FlagClass::CapturedByProbe));
    assert_eq!(language.bucket, CcArgBucket::ProbeKeyed);
    assert_eq!(
        language.normalized,
        vec!["-x".to_string(), "c++".to_string()]
    );
    assert_eq!(language.refusal, None);

    let include = analyze_cc_arg("-Ivendor", Dialect::Gnu);
    assert_eq!(include.class, Some(FlagClass::PreprocessorCaptured));
    assert_eq!(include.bucket, CcArgBucket::Preprocessor);
    assert_eq!(
        include.normalized,
        vec!["-I".to_string(), "vendor".to_string()]
    );

    let unknown = analyze_cc_arg("-funknown", Dialect::Gnu);
    assert_eq!(unknown.class, None);
    assert_eq!(unknown.bucket, CcArgBucket::TooHard);
    assert_eq!(unknown.refusal, Some("cc: unsupported flag"));
}

#[test]
fn unsupported_flag_reason_excludes_classified_mixed_flags() {
    let descs = refuse_descriptions(&[
        "cc",
        "-c",
        "foo.c",
        "-o",
        "foo.o",
        "-P",
        "-xc",
        "-Ofast",
        "-funknown",
    ]);
    let detail = descs
        .iter()
        .find(|d| d.contains("unsupported flag"))
        .expect("expected unsupported flags for the truly unmodeled args");
    assert!(
        detail.contains("-Ofast"),
        "reason should name -Ofast: {detail}"
    );
    assert!(
        detail.contains("-funknown"),
        "reason should name -funknown: {detail}"
    );
    assert!(
        !detail.contains("-P"),
        "reason should not include -P: {detail}"
    );
    assert!(
        !detail.contains("-xc"),
        "reason should not include -xc: {detail}"
    );
}

/// Issue #411 — `-TP`/`-TC` (force C++/C source) and `-ffile-reproducible`
/// classify as `CapturedByProbe`: they affect the object (language mode,
/// embedded paths) but clang resolves each into a distinct `-cc1` token,
/// so the resolved-token hash keys them.
#[test]
fn force_lang_and_file_reproducible_classify_as_probe_captured_issue_411() {
    assert_eq!(
        classify_cc_flag("-TP", Dialect::Cl),
        Some(FlagClass::CapturedByProbe)
    );
    assert_eq!(
        classify_cc_flag("/TP", Dialect::Cl),
        Some(FlagClass::CapturedByProbe)
    );
    assert_eq!(
        classify_cc_flag("-TC", Dialect::Cl),
        Some(FlagClass::CapturedByProbe)
    );
    assert_eq!(
        classify_cc_flag("-ffile-reproducible", Dialect::Cl),
        Some(FlagClass::CapturedByProbe)
    );
    assert_eq!(
        classify_cc_flag("-ffile-reproducible", Dialect::Gnu),
        Some(FlagClass::CapturedByProbe)
    );
    // `-TP`/`-TC` are clang-cl spellings; under the gnu dialect they are
    // not known flags (gnu uses `-x c++`), so they must refuse there.
    assert_eq!(classify_cc_flag("-TP", Dialect::Gnu), None);
    assert_eq!(classify_cc_flag("-TC", Dialect::Gnu), None);
}

/// Issue #411 — the `-Xclang` forwarded-flag classifier accepts the inert
/// cc1 dep-info / diagnostics flags Firefox forwards, and the bare value
/// tokens that follow them, but refuses any other forwarded flag so an
/// `-Xclang`-wrapped codegen flag can't slip past.
#[test]
fn xclang_forwarded_classifier_issue_411() {
    let cl = Dialect::Cl;
    assert_eq!(
        classify_xclang_forwarded("-MP", cl),
        Some(FlagClass::NoObjectEffect)
    );
    assert_eq!(
        classify_xclang_forwarded("-dependency-file", cl),
        Some(FlagClass::NoObjectEffect)
    );
    assert_eq!(
        classify_xclang_forwarded("-fansi-escape-codes", cl),
        Some(FlagClass::NoObjectEffect)
    );
    // The dep-target flags that MUST accompany `-dependency-file` (cc1
    // rejects it otherwise). These previously slipped past only because
    // the bare `-MT` token collided with the clang-cl CRT row; the
    // forwarding path must classify them on their own merits.
    assert_eq!(
        classify_xclang_forwarded("-MT", cl),
        Some(FlagClass::NoObjectEffect)
    );
    assert_eq!(
        classify_xclang_forwarded("-MQ", cl),
        Some(FlagClass::NoObjectEffect)
    );
    assert_eq!(
        classify_xclang_forwarded("-sys-header-deps", cl),
        Some(FlagClass::NoObjectEffect)
    );
    // A bare value (e.g. the dependency-file path, itself forwarded as
    // its own `-Xclang <path>`) is inert.
    assert_eq!(
        classify_xclang_forwarded("dom/ipc/Unified_cpp_dom_ipc5.cpp.pp", cl),
        Some(FlagClass::NoObjectEffect)
    );
    // #428: a forwarded flag that matches a modeled CapturedByProbe codegen
    // knob is allowed and keyed via the resolved cc1 probe (the bare operand
    // also forces the probe), so `-Xclang -ffp-contract=off` / `-ffast-math`
    // cache instead of passing through.
    assert_eq!(
        classify_xclang_forwarded("-ffp-contract=off", cl),
        Some(FlagClass::CapturedByProbe)
    );
    assert_eq!(
        classify_xclang_forwarded("-ffast-math", cl),
        Some(FlagClass::CapturedByProbe)
    );
    // An UNMODELED forwarded flag (not in CC_FLAGS) must still refuse —
    // not be swallowed blindly.
    assert_eq!(classify_xclang_forwarded("-mllvm", cl), None);
    assert_eq!(classify_xclang_forwarded("-fnot-a-real-flag", cl), None);
}

/// Issue #411 — a full Firefox/Windows clang-cl invocation: `-TP`,
/// `-ffile-reproducible`, and `-Xclang`-forwarded cc1 dep-info /
/// diagnostics flags. All must classify so the compile is cacheable
/// instead of passing through as "unsupported flag(s)".
#[test]
fn firefox_windows_clang_cl_compile_is_cacheable_issue_411() {
    let parsed = CcArgs::parse(&s(&[
        "clang-cl",
        "-c",
        "-TP",
        "-ffile-reproducible",
        "-Xclang",
        "-MP",
        "-Xclang",
        "-dependency-file",
        "-Xclang",
        "dom/ipc/Unified_cpp_dom_ipc5.cpp.pp",
        "-Xclang",
        "-MT",
        "-Xclang",
        "Unified_cpp_dom_ipc5.obj",
        "-Xclang",
        "-fansi-escape-codes",
        "-FoUnified_cpp_dom_ipc5.obj",
        "dom/ipc/Unified_cpp_dom_ipc5.cpp",
    ]))
    .unwrap();
    // The dep-file path must not be miscounted as a second source.
    assert_eq!(parsed.sources.len(), 1, "exactly one source TU");
    let descs: Vec<&str> = parsed
        .refuse_reasons(&[])
        .iter()
        .map(|r| r.description())
        .collect();
    assert!(
        !descs.iter().any(|d| d.contains("unsupported flag")),
        "issue #411 flags must all classify; got: {descs:?}"
    );
    // `-TP` / `-ffile-reproducible` are CapturedByProbe, so the resolved
    // `-###` invocation is required to key them safely.
    assert!(
        cc_flags_need_resolved_invocation(&parsed),
        "probe-captured flags must force the resolved invocation"
    );
}

/// Issue #428: a `-Xclang`-forwarded flag that matches a modeled
/// `CapturedByProbe` codegen knob now CACHES — Firefox's Windows clang-cl
/// build passes `-Xclang -ffp-contract=off` on ~every TU, and the resolved
/// cc1 probe records the forwarded flag, so the key differentiates it. An
/// UNMODELED `-Xclang` codegen flag still refuses (the #411 boundary holds
/// for anything not in `CC_FLAGS` — the relaxation is principled, not blind).
#[test]
fn xclang_forwarded_modeled_knob_caches_unmodeled_refuses_issue_428() {
    // Modeled knob via -Xclang: must NOT refuse.
    let ok = refuse_descriptions(&[
        "clang-cl",
        "-c",
        "-Xclang",
        "-ffp-contract=off",
        "-Foa.obj",
        "a.cpp",
    ]);
    assert!(
        !ok.iter().any(|d| d.contains("unsupported flag")),
        "-Xclang -ffp-contract=off must classify (cache), got: {ok:?}"
    );
    // Unmodeled forwarded flag: must still refuse, naming the flag.
    let bad = refuse_descriptions(&[
        "clang-cl",
        "-c",
        "-Xclang",
        "-fnot-a-real-codegen-flag",
        "-Foa.obj",
        "a.cpp",
    ]);
    let detail = bad
        .iter()
        .find(|d| d.contains("unsupported flag"))
        .expect("an UNMODELED -Xclang flag must still refuse");
    assert!(
        detail.contains("-fnot-a-real-codegen-flag"),
        "reason should name the unmodeled forwarded flag: {detail}"
    );
}

#[test]
fn probe_captured_flags_require_resolved_invocation() {
    let needs_probe =
        CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", "-fno-rtti"])).unwrap();
    assert!(cc_flags_need_resolved_invocation(&needs_probe));

    let modeled_only =
        CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", "-O2", "-P"])).unwrap();
    assert!(!cc_flags_need_resolved_invocation(&modeled_only));
}

// Unix-only: uses `/usr/bin/true` as a stand-in "compiler" that accepts
// `--version` but emits no `-cc1` line. There is no equivalent always-present
// no-op binary on Windows (spawning `true` there fails outright), and the
// guard's logic itself is covered cross-platform by
// `probe_captured_flags_require_resolved_invocation`.
#[cfg(unix)]
#[test]
fn cache_key_refuses_probe_captured_flags_without_resolved_invocation() {
    // `/usr/bin/true` accepts `--version` but produces no `-###`
    // `-cc1` line. That isolates the resolved-invocation guard
    // before the preprocessor hash runs. Every `CapturedByProbe`
    // shape fails closed here; `-gdwarf-2` pins the #838 row.
    let compiler = CcCompiler::new();
    for flag in ["-fno-rtti", "-gdwarf-2", "-gfull"] {
        let parsed = compiler
            .parse(&s(&["true", "-c", "foo.c", "-o", "foo.o", flag]))
            .unwrap();
        let cache = tempfile::tempdir().unwrap();
        let file_hasher = crate::cache_key::FileHasher::new();
        let path_normalizer = crate::path_normalizer::PathNormalizer::empty();
        let ctx = KeyCtx {
            invocation_env: &crate::invocation::InvocationEnv::capture(),
            file_hasher: &file_hasher,
            path_normalizer: &path_normalizer,
            cache_dir: cache.path(),
            key_salt: None,
            key_env_vars: &[],
            extra_inputs_digest: None,
            build_script_inputs_digest: None,
        };

        let err = match compiler.cache_key_with(&parsed, &ctx, CcKeyDiscovery::Expansion) {
            Err(err) => err.to_string(),
            _ => panic!("expected a cache key error"),
        };
        assert!(
            err.contains("resolved invocation unavailable"),
            "expected resolved-invocation refusal for {flag}, got: {err}"
        );
    }
}

#[test]
fn preprocess_mode_refusal_does_not_report_classified_flags_as_unsupported() {
    let descs = refuse_descriptions(&["cc", "-E", "-xc", "-P", "foo.c"]);
    assert!(
        descs.is_empty(),
        "-E to stdout with classified flags must cache, got: {descs:?}"
    );
}

#[test]
fn refuses_preprocess_and_assemble_modes() {
    let preprocess = refuse_descriptions(&["cc", "-E", "foo.c"]);
    assert!(
        preprocess.is_empty(),
        "-E to stdout must cache, got: {preprocess:?}"
    );

    let assemble = refuse_descriptions(&["cc", "-S", "foo.c"]);
    assert!(
        assemble.iter().any(|d| d.contains("assembly")),
        "expected assembly-mode refuse without -o, got: {assemble:?}"
    );
    let named = refuse_descriptions(&["cc", "-S", "foo.c", "-o", "foo.s"]);
    assert!(named.is_empty(), "-S -o must cache, got: {named:?}");
    let cl = refuse_descriptions(&["clang-cl", "-S", "foo.c", "-o", "foo.s"]);
    assert!(
        cl.iter().any(|d| d.contains("assembly")),
        "clang-cl -S stays refused, got: {cl:?}"
    );
}

#[test]
fn assembly_output_is_a_compiler_output_and_its_own_key() {
    let named = CcArgs::parse(&s(&["cc", "-S", "foo.c", "-o", "out/foo.s", "-MD"])).unwrap();
    assert_eq!(
        named.compiler_output_paths(),
        [PathBuf::from("out/foo.s"), PathBuf::from("out/foo.d")]
    );
    let default = CcArgs::parse(&s(&["cc", "-S", "src/foo.c"])).unwrap();
    assert_eq!(default.compiler_output_paths(), [PathBuf::from("foo.s")]);

    let temp = tempfile::tempdir().unwrap();
    let fake_cc = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_cc_constant_output.sh");
    let source = temp.path().join("unit.c");
    std::fs::write(&source, "int x;\n").unwrap();
    let compiler = CcCompiler::new();
    let file_hasher = crate::cache_key::FileHasher::new();
    let normalizer = crate::path_normalizer::PathNormalizer::empty();
    let env = crate::invocation::InvocationEnv::capture();
    let cache = temp.path().join("cache");
    let ctx = KeyCtx { invocation_env: &env, file_hasher: &file_hasher, path_normalizer: &normalizer, cache_dir: &cache, key_salt: None, key_env_vars: &[], extra_inputs_digest: None, build_script_inputs_digest: None };
    let key = |mode: &str, out: &str| {
        let args = [fake_cc.to_string_lossy().into_owned(), mode.into(), source.to_string_lossy().into_owned(), "-o".into(), out.into()];
        compiler.key_for_test(&compiler.parse(&args).unwrap(), &ctx)
    };
    assert_ne!(key("-S", "unit.o"), key("-c", "unit.o"), "-S and -c never share an entry");
}

/// Non-`-c` mode refusals (preprocessor, assembly, link,
/// output-to-stdout) must NOT carry "unsupported flag(s)" noise.
/// Mixing them mis-categorizes a correctly-refused non-compile
/// as a kache classifier gap. Each refusal is `Unsupported` with
/// "(not yet supported)" in the message — none of these are
/// conceptually uncacheable, just deferred.
#[test]
fn non_compile_refusal_does_not_carry_unsupported_flag_noise() {
    let compiler = CcCompiler::new();

    // Preprocessor-to-stdout is cacheable; classified flags must not
    // invent an "unsupported flag" refusal.
    let parsed = compiler
        .parse(&s(&["cc", "-xc", "-P", "-E", "foo.c"]))
        .unwrap();
    let reasons = compiler.refuse_reasons(&parsed);
    let descs: Vec<_> = reasons.iter().map(|r| r.description()).collect();
    assert!(descs.is_empty(), "-E to stdout must cache, got: {descs:?}");

    // Link mode — also `Unsupported` with "— not yet".
    // Same short-circuit: the flag classifier's complaint about
    // `-fuse-ld=lld` would be misleading because the issue is
    // "link mode", not the flag.
    let parsed = compiler
        .parse(&s(&["cc", "foo.o", "-fuse-ld=lld", "-o", "out"]))
        .unwrap();
    let reasons = compiler.refuse_reasons(&parsed);
    let descs: Vec<_> = reasons.iter().map(|r| r.description()).collect();
    assert!(
        descs.iter().any(|d| d.contains("link mode")),
        "link mode must be reported, got: {descs:?}"
    );
    let compiler = CcCompiler::new();
    let parsed = compiler.parse(&s(&["cc", "foo.o", "-o", "foo"])).unwrap();
    let reasons = compiler.refuse_reasons(&parsed);
    assert!(
        reasons
            .iter()
            .any(|r| { matches!(r, RefuseReason::Unsupported(d) if d.contains("cc link mode")) }),
        "link mode is always refused, got: {reasons:?}"
    );
    assert!(
        !descs.iter().any(|d| d.contains("unsupported flag")),
        "link-mode refusal must not carry 'unsupported flag' noise, got: {descs:?}"
    );
    assert!(
        reasons
            .iter()
            .any(|r| matches!(r, RefuseReason::Unsupported(d) if d.contains("link mode"))),
        "link mode must classify as Unsupported (roadmap), got: {reasons:?}"
    );
}

/// The complement: a real single-source compile with a single
/// unmodeled flag MUST still report "unsupported flag(s)" — that
/// case is exactly what the bench's "classifier gap" bucket is
/// for, and what the next CC_FLAGS row would fix.
#[test]
fn compile_mode_unmodeled_flag_still_reports_unsupported_flag() {
    let descs = refuse_descriptions(&["cc", "-c", "foo.c", "-o", "foo.o", "-Ofast"]);
    assert!(
        descs.iter().any(|d| d.contains("unsupported flag")),
        "compile-mode unmodeled flag must still report 'unsupported flag', got: {descs:?}"
    );
}

#[test]
fn refuses_nothing_for_clean_compile_invocation() {
    // The shape we WANT to cache: compile-only, single source,
    // explicit output, common flags. Only the skeleton catch-all
    // should fire (added in Compiler::refuse_reasons, not in
    // CcArgs::refuse_reasons), so the parser-level check is empty.
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        "src/foo.c",
        "-o",
        "build/foo.o",
        "-O2",
        "-g",
        "-fPIC",
        "-Iinclude",
    ]))
    .unwrap();
    assert!(
        parsed.refuse_reasons(&[]).is_empty(),
        "clean compile invocation should have no parser-level refuse reasons; got: {:?}",
        parsed.refuse_reasons(&[])
    );
}

// ── Compiler trait: refuse / execute / classify ─────────────

#[test]
fn refuse_reasons_empty_for_cacheable_single_source_compile() {
    // The skeleton catch-all is GONE. A single-source `-c`
    // compile with no unsafe flags now produces an EMPTY refuse
    // list — that's the signal to the wrapper that the
    // invocation is cacheable. When this test starts failing,
    // either a new refuse rule landed (intentional) or caching
    // got accidentally disabled (the bug to investigate).
    let compiler = CcCompiler::new();
    let parsed = compiler
        .parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o"]))
        .unwrap();
    assert!(
        compiler.refuse_reasons(&parsed).is_empty(),
        "single-source -c compile must be cacheable, got: {:?}",
        compiler
            .refuse_reasons(&parsed)
            .iter()
            .map(|r| r.description())
            .collect::<Vec<_>>()
    );
}

#[test]
fn refuse_reasons_refuses_link_mode() {
    // Link (the default mode — no `-c`) is not cacheable in this
    // phase. Whole-program caching is a separate, harder problem.
    let compiler = CcCompiler::new();
    let parsed = compiler.parse(&s(&["cc", "foo.c", "-o", "foo"])).unwrap();
    let descs: Vec<_> = compiler
        .refuse_reasons(&parsed)
        .iter()
        .map(|r| r.description())
        .collect();
    assert!(
        descs.iter().any(|d| d.contains("link mode")),
        "link invocation must be refused, got: {descs:?}"
    );
}

#[test]
fn refuse_reasons_refuses_multi_source_compile() {
    // `-c a.c b.c` produces two .o files — outside the
    // single-translation-unit cache model. Per-source caching is
    // on the roadmap, message reads as deferral.
    let compiler = CcCompiler::new();
    let parsed = compiler.parse(&s(&["cc", "-c", "a.c", "b.c"])).unwrap();
    let reasons = compiler.refuse_reasons(&parsed);
    let descs: Vec<_> = reasons.iter().map(|r| r.description()).collect();
    assert!(
        descs.iter().any(|d| d.contains("multi-source")),
        "multi-source compile must be refused, got: {descs:?}"
    );
    assert!(
        descs.iter().any(|d| d.contains("— not yet")),
        "multi-source message must read as deferral, got: {descs:?}"
    );
}

// ── object_output_path ──────────────────────────────────────

#[test]
fn object_output_path_uses_explicit_dash_o() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "src/foo.c", "-o", "build/foo.o"])).unwrap();
    assert_eq!(
        parsed.object_output_path(),
        Some(PathBuf::from("build/foo.o"))
    );
}

#[test]
fn object_output_path_defaults_to_source_stem_dot_o() {
    // Without `-o`, gcc/clang default the object name to the
    // source stem + `.o` in the current directory.
    let parsed = CcArgs::parse(&s(&["cc", "-c", "src/foo.c"])).unwrap();
    assert_eq!(parsed.object_output_path(), Some(PathBuf::from("foo.o")));
}

#[test]
fn object_output_path_defaults_to_obj_for_clang_cl() {
    let cl = CcArgs::parse(&s(&["clang-cl", "-c", "foo.c"])).unwrap();
    assert_eq!(cl.object_output_path().unwrap().to_str(), Some("foo.obj"));
    let gnu = CcArgs::parse(&s(&["gcc", "-c", "foo.c"])).unwrap();
    assert_eq!(gnu.object_output_path().unwrap().to_str(), Some("foo.o"));
}

#[test]
fn depinfo_output_path_uses_mf_or_object_stem() {
    let explicit = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-MMD", "-MF", "deps/foo.d"])).unwrap();
    assert_eq!(
        explicit.depinfo_output_path(),
        Some(PathBuf::from("deps/foo.d"))
    );

    let derived = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "obj/foo.o", "-MMD"])).unwrap();
    assert_eq!(
        derived.depinfo_output_path(),
        Some(PathBuf::from("obj/foo.d"))
    );
    assert_eq!(derived.depinfo_anchor(), Some(PathBuf::from("obj")));
}

// ── build_preprocess_args ───────────────────────────────────

/// #1004: the key probe expands `__FILE__` the way the compile will, so a
/// root left in the expansion really is a literal the object will carry.
#[test]
fn key_probe_runs_with_the_compile_prefix_maps() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o"])).unwrap();
    let maps = vec![
        CcPrefixMap {
            from: "/w/src".to_string(),
            to: "<CC_SOURCE>".to_string(),
        },
        CcPrefixMap {
            from: "/w".to_string(),
            to: CC_ROOT_SENTINEL.to_string(),
        },
    ];
    let pp = key_preprocess_args(&parsed, &maps);
    let mut expected = build_preprocess_args(&parsed);
    expected.extend(file_prefix_map_args(&maps));
    assert_eq!(pp, expected);
    assert_eq!(
        key_preprocess_args(&parsed, &[]),
        build_preprocess_args(&parsed)
    );

    // The maps go ahead of a `--` separator, as in the real compile, or the
    // driver would read them as extra inputs.
    let separated = CcArgs::parse(&s(&["clang", "-c", "-o", "foo.o", "--", "foo.c"])).unwrap();
    let pp = key_preprocess_args(&separated, &maps);
    let separator = pp.iter().position(|a| a == "--").expect("`--` is kept");
    let first_map = pp
        .iter()
        .position(|a| a.starts_with("-ffile-prefix-map="))
        .expect("maps are passed");
    assert!(first_map < separator, "{pp:?}");
}

#[test]
fn build_preprocess_args_forces_dash_e_keeps_line_markers_and_strips_mode() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", "foo.o", "-O2", "-Iinc", "-P"])).unwrap();
    let pp = build_preprocess_args(&parsed);
    assert_eq!(&pp[0], "-E");
    // Line markers place every line; a caller's -P must not drop them.
    assert!(!pp.iter().any(|a| a == "-P"), "{pp:?}");
    // -c and -o <arg> stripped (no file redirection of pp output).
    assert!(!pp.iter().any(|a| a == "-c"));
    assert!(!pp.iter().any(|a| a == "-o"));
    assert!(!pp.iter().any(|a| a == "foo.o"));
    // Preprocessing-relevant flags kept.
    assert!(pp.iter().any(|a| a == "-O2"));
    assert!(pp.iter().any(|a| a == "-Iinc"));
    assert!(pp.iter().any(|a| a == "foo.c"));
}

#[test]
fn build_preprocess_args_strips_dep_info_flags() {
    // -MF would redirect dep-info output; -MMD/-MD/-MT are
    // irrelevant to preprocessor *content*. All stripped.
    let parsed = CcArgs::parse(&s(&[
        "cc", "-c", "foo.c", "-MMD", "-MF", "foo.d", "-MT", "foo.o",
    ]))
    .unwrap();
    let pp = build_preprocess_args(&parsed);
    for stripped in &["-MMD", "-MF", "foo.d", "-MT", "foo.o"] {
        assert!(
            !pp.iter().any(|a| a == stripped),
            "{stripped} should be stripped from preprocess args, got {pp:?}"
        );
    }
}

#[test]
fn build_preprocess_args_uses_slash_e_for_clang_cl() {
    use crate::compiler::flags::Dialect;
    let cl = CcArgs::parse(&s(&["clang-cl", "-c", "a.c", "-DFOO"])).unwrap();
    assert_eq!(cl.family.dialect(), Dialect::Cl);
    let args = build_preprocess_args(&cl);
    assert_eq!(args.first().map(String::as_str), Some("/E"));
    assert!(!args.iter().any(|a| a == "-E" || a == "-P"));
    assert!(args.iter().any(|a| a == "-DFOO"));
    assert!(args.iter().any(|a| a == "a.c"));
    assert!(!args.iter().any(|a| a == "-c"));
    let gnu = CcArgs::parse(&s(&["gcc", "-c", "a.c"])).unwrap();
    let g = build_preprocess_args(&gnu);
    assert_eq!(g, ["-E", "a.c"]);
}

#[test]
fn line_markers_are_split_from_the_text_and_prefix_mapped() {
    let maps = [CcPrefixMap {
        from: "/w/tree".to_string(),
        to: "/kache/cc-root".to_string(),
    }];
    let expansion = b"# 1 \"/w/tree/a.c\"\nint a;\n\n#line 30 \"/w/tree/b.h\"\nint b;\n# define not_a_marker\n";
    let (text, layout) = split_line_markers(expansion, &maps);
    assert_eq!(text, b"int a;\n\nint b;\n# define not_a_marker\n");
    assert_eq!(
        layout.unwrap(),
        b"# 1 \"/kache/cc-root/a.c\"\n\n\n#line 30 \"/kache/cc-root/b.h\"\n\n\n".to_vec()
    );
    let (text, layout) = split_line_markers(b"preprocessed unit\n", &maps);
    assert_eq!(text, b"preprocessed unit\n");
    assert!(layout.is_none());
}

#[test]
fn code_moved_to_another_line_changes_the_expansion_key() {
    // `-E -P` collapses a long blank run, so a comment block grown from 20 to
    // 30 lines expanded identically; only the markers place the code.
    let at = |line: u32| format!("# {line} \"a.c\"\nint f(void) {{ return 1; }}\n").into_bytes();
    let key = |expansion: &[u8]| {
        let (text, layout) = split_line_markers(expansion, &[]);
        fold_line_layout(hash_cc_expansion(text, &[]).hash, layout.as_deref())
    };
    assert_eq!(split_line_markers(&at(22), &[]).0, split_line_markers(&at(32), &[]).0);
    assert_ne!(key(&at(22)), key(&at(32)));
    assert_eq!(key(&at(22)), key(&at(22)));
    let unmarked = hash_cc_expansion(b"int x;\n".to_vec(), &[]).hash;
    assert_eq!(fold_line_layout(unmarked.clone(), None), unmarked);
}

#[test]
fn preprocess_dep_capture_is_complete_for_both_dialects() {
    let dep = || "memo inputs.d".to_string();
    let gnu = CcArgs::parse(&s(&["gcc", "-c", "a.c"])).unwrap();
    let gnu_args = add_preprocess_dep_capture(&gnu, build_preprocess_args(&gnu), dep());
    assert!(gnu_args.windows(2).any(|args| args == ["-MD", "-MF"]));
    assert!(gnu_args.iter().any(|arg| arg == "memo inputs.d"));

    let cl = CcArgs::parse(&s(&["clang-cl", "-c", "a.c"])).unwrap();
    let cl_args = add_preprocess_dep_capture(&cl, build_preprocess_args(&cl), dep());
    assert!(
        cl_args
            .windows(2)
            .any(|args| args == ["-Xclang", "-dependency-file"])
    );
    assert!(
        cl_args
            .windows(2)
            .any(|args| args == ["-Xclang", "-sys-header-deps"]),
        "clang-cl memo dependency capture must include system headers"
    );
}

#[test]
fn preprocess_dependency_parser_handles_make_escapes_and_continuations() {
    let cwd = Path::new("work/project");
    let raw = concat!(
        "__kache_preprocess_memo: src/main.c ab/header.h include/a\\ b.h \\\r\n",
        " include/hash\\#tag.h \\\n",
        " include/cash$$value.h include/single$value.h C:\\sdk\\header.h\n",
    );
    let actual = parse_preprocess_dependencies(raw, cwd).unwrap();
    let mut expected = vec![
        PathBuf::from("C:\\sdk\\header.h"),
        cwd.join("ab/header.h"),
        cwd.join("include/a b.h"),
        cwd.join("include/cash$value.h"),
        cwd.join("include/hash#tag.h"),
        cwd.join("include/single$value.h"),
        cwd.join("src/main.c"),
    ];
    expected.sort();
    assert_eq!(actual, expected);
}

#[test]
fn cc_memo_os_bytes_preserves_distinct_values() {
    assert_ne!(
        crate::cache_key::env_os_key_bytes(OsStr::new("compiler-a")),
        crate::cache_key::env_os_key_bytes(OsStr::new("compiler-b"))
    );
}

#[test]
fn fold_cc_memo_field_changes_and_separates_hashes() {
    let mut first = blake3::Hasher::new();
    fold_cc_memo_field(&mut first, b"arg", b"one");

    let mut second = blake3::Hasher::new();
    fold_cc_memo_field(&mut second, b"arg", b"two");

    assert_ne!(first.finalize(), blake3::Hasher::new().finalize());
    assert_ne!(first.finalize(), second.finalize());
}

/// A release that records v5 memos rewrites a memo row in place when it
/// records the same key, and the row does not say which release wrote it.
/// Rows recorded before the settle and single-read rules must never answer
/// a lookup of this release, so its keys are never the v5 ones.
#[test]
fn a_memo_key_from_before_the_settle_rules_is_never_todays() {
    // The key folds the working directory and keyed variables, which other
    // tests change under this lock.
    let _lock = crate::test_support::process_state_test_lock();
    let compiler = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let parsed = CcArgs::parse(&[compiler, "-c".to_string(), "memo-source.c".to_string()]).unwrap();
    let today = cc_preprocess_memo_key(&parsed, &[], "test compiler version").unwrap();
    assert_eq!(
        today,
        cc_preprocess_memo_key(&parsed, &[], "test compiler version").unwrap()
    );
    let before = cc_preprocess_memo_key_as(
        b"cc-preprocess-memo-v5",
        &parsed,
        &[],
        "test compiler version",
    )
    .unwrap();
    assert_ne!(today, before);
    let content_only = cc_preprocess_memo_key_as(
        b"cc-preprocess-memo-v6",
        &parsed,
        &[],
        "test compiler version",
    )
    .unwrap();
    assert_ne!(
        today, content_only,
        "a memo storing a content-only digest must not answer the current read-set key"
    );
    let unguarded = cc_preprocess_memo_key_as(
        b"cc-preprocess-memo-v7",
        &parsed,
        &[],
        "test compiler version",
    )
    .unwrap();
    assert_ne!(
        today, unguarded,
        "an old memo has no include-resolution proof"
    );
    let unpinned = cc_preprocess_memo_key_as(
        b"cc-preprocess-memo-v8",
        &parsed,
        &[],
        "test compiler version",
    )
    .unwrap();
    assert_ne!(
        today, unpinned,
        "an old memo did not verify the compiler's epoch support"
    );
    let old_env = cc_preprocess_memo_key_as(
        b"cc-preprocess-memo-v9",
        &parsed,
        &[],
        "test compiler version",
    ).unwrap();
    assert_ne!(today, old_env, "an old memo omitted driver environment inputs");
    let unchecked_timestamp = cc_preprocess_memo_key_as(
        b"cc-preprocess-memo-v10", &parsed, &[], "test compiler version",
    ).unwrap();
    assert_ne!(today, unchecked_timestamp, "an old memo skipped the pinned timestamp check");
    let root = tempfile::tempdir().unwrap();
    let cache = kache_store::file_hash::FileHashCache::open(&root.path().join("index.db")).unwrap();
    let input = crate::cache_key::CcPreprocessMemoInput {
        name: "memo-source.c".into(), content: "old-content".into(), mapped: "old-content".into(),
        fingerprint: crate::cache_key::FileFingerprint {
            path: "/old/memo-source.c".into(), size: 1, mtime_ns: 1, ctime_ns: 1, inode: 1,
        }, observed_ns: 0,
    };
    cache.put_cc_preprocess_memo_inputs(&unchecked_timestamp, "stale-v10-digest", std::slice::from_ref(&input)).unwrap();
    assert!(cache.get_cc_preprocess_memo(&unchecked_timestamp).unwrap().is_some());
    for schema in [b"cc-preprocess-memo-v11", b"cc-preprocess-memo-v12"] {
        let old_native_env = cc_preprocess_memo_key_as(
            schema, &parsed, &[], "test compiler version",
        ).unwrap();
        assert_ne!(today, old_native_env, "old memos did not distinguish opaque drivers");
        cache.put_cc_preprocess_memo_inputs(&old_native_env, "stale-native-env-digest", std::slice::from_ref(&input)).unwrap();
        assert!(cache.get_cc_preprocess_memo(&old_native_env).unwrap().is_some());
    }
    assert!(cache.get_cc_preprocess_memo(&today).unwrap().is_none());
}

#[test]
fn opaque_preprocess_memo_keys_arbitrary_environment() {
    let compiler = std::env::current_exe().unwrap().to_string_lossy().into_owned();
    let mut parsed = CcArgs::parse(&[compiler, "-c".into(), "unit.c".into()]).unwrap();
    let key = |parsed: &CcArgs, native| cc_preprocess_memo_key_for_driver(
        CC_PREPROCESS_MEMO_SCHEMA, parsed, &[], "clang version test", native,
    ).unwrap();
    parsed.invocation_env.set("BUILD_VARIANT", "signed");
    let native = key(&parsed, true);
    let opaque = key(&parsed, false);
    parsed.invocation_env.set("BUILD_VARIANT", "unsigned");
    assert_eq!(native, key(&parsed, true));
    assert_ne!(opaque, key(&parsed, false));
}

#[test]
fn cc_preprocess_memo_key_is_blake3_digest() {
    let compiler = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let parsed = CcArgs::parse(&[compiler, "-c".to_string(), "memo-source.c".to_string()]).unwrap();
    let key = cc_preprocess_memo_key(&parsed, &[], "test compiler version").unwrap();

    assert_eq!(key.len(), 64);
    assert!(
        key.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
}

/// A variable that cannot reach the preprocessor must not give every
/// invocation its own memo, and one that can must still be keyed.
/// The mapped-content hash is what decides whether two checkouts share an
/// expansion, so it has to be a real digest of the mapped bytes: equal
/// where the maps make the contents equal, different otherwise, and
/// absent for a file that cannot be read.
#[test]
fn cc_mapped_content_hash_digests_the_mapped_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.h");
    let b = dir.path().join("b.h");
    std::fs::write(&a, "#define P \"/work/one/out\"\n").unwrap();
    std::fs::write(&b, "#define P \"/work/two/out\"\n").unwrap();

    let maps = vec![
        CcPrefixMap {
            from: "/work/one".to_string(),
            to: "/kache/root".to_string(),
        },
        CcPrefixMap {
            from: "/work/two".to_string(),
            to: "/kache/root".to_string(),
        },
    ];
    let hash_a = cc_mapped_content_hash(&a, &maps).unwrap();
    let hash_b = cc_mapped_content_hash(&b, &maps).unwrap();
    assert_eq!(
        hash_a.mapped.len(),
        64,
        "a blake3 digest, not a placeholder"
    );
    assert_eq!(
        hash_a.mapped, hash_b.mapped,
        "contents the maps make equal must hash equal"
    );
    // The raw digest names the bytes the mapped one was taken from.
    assert_eq!(hash_a.raw, crate::cache_key::hash_file(&a).unwrap());
    assert_eq!(hash_b.raw, crate::cache_key::hash_file(&b).unwrap());
    // The digest is of the MAPPED bytes, so it is not the raw digest.
    assert_ne!(
        hash_a.mapped, hash_a.raw,
        "mapping must actually change what is hashed"
    );
    // And two files the maps do not reconcile stay apart.
    assert_ne!(
        hash_a.mapped,
        cc_mapped_content_hash(&b, &[]).unwrap().mapped,
        "without the maps the two contents differ"
    );
    assert_eq!(
        cc_mapped_content_hash(&dir.path().join("absent.h"), &maps),
        None,
        "an unreadable input cannot be reused"
    );
}

#[test]
fn timestamp_key_tracks_invocation_and_header_mtimes() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("unit.c");
    let header = dir.path().join("unit.h");
    fs::write(&source, "const char *stamp = STAMP;\n").unwrap();
    fs::write(&header, "#define STAMP __TIMESTAMP__\n").unwrap();
    let parsed = CcArgs::parse_for(
        &s(&["gcc", "-c", "unit.c"]),
        &InvocationEnv::from_parts(
            [("SOURCE_DATE_EPOCH", "0")],
            Some(dir.path().to_owned()),
            None,
            dir.path().to_owned(),
        ),
    ).unwrap();
    let inputs = [source.clone(), header.clone()];
    let key = || cc_timestamp_key(&parsed, &inputs, &[], None).unwrap().unwrap();
    let first = key();
    assert_eq!(first, key(), "unchanged inputs retain reuse");
    for path in &inputs {
        let before = key();
        fs::File::open(path).unwrap().set_modified(
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
        ).unwrap();
        assert_ne!(before, key(), "{} mtime matters", path.display());
    }
    assert_eq!(cc_timestamp_key(&parsed, &[], &[], None).unwrap(), None);
    assert!(cc_timestamp_key(&parsed, &[dir.path().join("absent")], &[], None).is_err());
    fs::write(&header, "#define STAMP 1\n").unwrap();
    assert_eq!(cc_timestamp_key(&parsed, &inputs, &[], None).unwrap(), None);
    for bytes in [b"__TIMESTAMP__".as_slice(), b"__TIME ## STAMP__", b"__TIME %:%: STAMP__", b"__TIME\\\nSTAMP__", b"__TIME\\\r\nSTAMP__"] {
        assert!(cc_timestamp_may_expand(bytes));
    }
    assert!(!cc_timestamp_may_expand(b"__DATE__ __TIME__"));
}

#[test]
fn timestamp_detector_preserves_filtered_spelling_semantics() {
    fn previous(bytes: &[u8]) -> bool {
        let spelling: Vec<u8> = bytes.iter().copied()
            .filter(|byte| byte.is_ascii_alphanumeric() || *byte == b'_').collect();
        spelling.windows(b"__TIMESTAMP__".len()).any(|word| word == b"__TIMESTAMP__")
    }
    let cases: &[&[u8]] = &[
        b"", b"ordinary text", b"__DATE__ __TIME__", b"__TIMESTAMP__",
        b"prefix___TIMESTAMP___suffix", b"__TIME ## STAMP__", b"__TIME %:%: STAMP__",
        b"__TIME\\\nSTAMP__", b"__TIME\\\r\nSTAMP__", b"__TIME??/\nSTAMP__",
        b"_/**/_TIME/**/STAMP__", b"__TIME\\STAMP__", b"__TIME\\u0053TAMP__",
        b"__TIME\\x53TAMP__", b"__TIME\x00STAMP__", b"__TIME\xffSTAMP__",
        b"___TIMESTAMx__ __TIMESTAMP__", b"__TIMESTAM", b"__TIMESTAMPS__",
        b"#define STAMP __TIMESTAMP__\n", b"-DSTAMP=__TIME##STAMP__",
    ];
    for bytes in cases {
        assert_eq!(cc_timestamp_may_expand(bytes), previous(bytes), "{bytes:?}");
    }
    for separator in [b"".as_slice(), b" ", b"/**/", b"##", b"%:%:", b"\\\n", b"\\\r\n", b"\\", b"??/\n", b"\0", b"\xff"] {
        for split in 0..=b"__TIMESTAMP__".len() {
            let bytes = [&b"__TIMESTAMP__"[..split], separator, &b"__TIMESTAMP__"[split..]].concat();
            assert_eq!(cc_timestamp_may_expand(&bytes), previous(&bytes), "{bytes:?}");
            assert!(cc_timestamp_may_expand(&bytes));
        }
    }
}

#[test]
fn timestamp_scan_records_reject_corruption_and_other_contents() {
    let content = "a".repeat(64);
    for sensitive in [false, true] {
        let record = cc_timestamp_scan_record(&content, sensitive);
        assert!(cc_timestamp_scan_valid(&content, &record));
        assert!(!cc_timestamp_scan_valid(&"b".repeat(64), &record));
        let mut corrupted = record.into_bytes();
        corrupted[0] = if sensitive { b'0' } else { b'1' };
        assert!(!cc_timestamp_scan_valid(&content, std::str::from_utf8(&corrupted).unwrap()));
    }
    for record in ["", "0", "1:broken", "garbage"] {
        assert!(!cc_timestamp_scan_valid(&content, record));
    }
}

#[test]
fn timestamp_projection_reads_the_existing_header_analysis_format() {
    let content = "a".repeat(64);
    for sensitive in [false, true] {
        let analysis = CcHeaderAnalysis {
            probes: cc_header_probe_scan(b"#define HEADER \"some/file.h\"\n#if __has_include(HEADER)\n#endif\n"),
            timestamp: cc_timestamp_scan_record(&content, sensitive),
        };
        let text = deser_json::to_string(&analysis).unwrap();
        assert_eq!(cc_header_timestamp_sensitive(&text, &content), Some(sensitive));
        assert_eq!(cc_header_timestamp_sensitive(&text, &"b".repeat(64)), None);
        let full: CcHeaderAnalysis = deser_json::from_str(&text).unwrap();
        assert_eq!(full.timestamp, analysis.timestamp);
    }
    assert_eq!(cc_header_timestamp_sensitive("", &content), None);
    assert_eq!(cc_header_timestamp_sensitive("{}", &content), None);
    for probes in ["[", "{bad}", "\"unterminated", "[true false]"] {
        let text = format!(r#"{{"probes":{probes},"timestamp":"{}"}}"#, cc_timestamp_scan_record(&content, false));
        assert_eq!(cc_header_timestamp_sensitive(&text, &content), None, "{text}");
    }
}

#[test]
fn timestamp_only_cache_entries_are_upgraded_before_resolving_probes() {
    let dir = tempfile::tempdir().unwrap();
    let header = dir.path().join("probe.h");
    fs::write(&header, format!("#if __has_include(<{}/absent.h>)\n#endif\n", dir.path().display())).unwrap();
    let inputs = [header];
    let hasher = crate::cache_key::FileHasher::persistent(&dir.path().join("index.sqlite"));
    let contents = hasher.cc_content_hashes(&inputs).unwrap();
    hasher.cc_header_scans(&inputs, CC_HEADER_SCAN_VERSION, &|_| {
        Ok((contents[0].clone(), format!(r#"{{"probes":42,"timestamp":"{}"}}"#, cc_timestamp_scan_record(&contents[0], false))))
    }).unwrap();
    assert!(!cc_header_timestamps_sensitive(&inputs, &contents, &hasher).unwrap());
    assert!(matches!(cc_header_scan_cache().lock().unwrap().scans.get(&contents[0]), Some(CcCachedHeaderScan::Timestamp(false))));
    let probes = cc_resolve_read_set_probes(&inputs, &contents, "", &hasher).unwrap();
    assert_eq!(probes.inputs.len(), 1);
    assert_eq!(probes.inputs[0].1.len(), 1);
    let mut cache = cc_header_scan_cache().lock().unwrap();
    assert!(matches!(cache.scans.get(&contents[0]), Some(CcCachedHeaderScan::Parsed(_))));
    cache.insert_timestamp(contents[0].clone(), true, 1);
    assert!(matches!(cache.scans.get(&contents[0]), Some(CcCachedHeaderScan::Parsed(_))));
}

#[test]
fn timestamp_projection_cannot_repair_an_unreadable_input() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stamp.h");
    fs::write(&path, format!("/* {} */\n#define STAMP __TIMESTAMP__\n", dir.path().display())).unwrap();
    let paths = [path.clone()];
    let hasher = crate::cache_key::FileHasher::persistent(&dir.path().join("index.sqlite"));
    hasher.cc_header_scans(&paths, CC_HEADER_SCAN_VERSION, &|path| {
        Ok((crate::cache_key::hash_file(path)?, "{}".into()))
    }).unwrap();
    fs::rename(&path, dir.path().join("hidden.h")).unwrap();
    assert!(cc_timestamp_inputs_sensitive(&paths, Some(&hasher)).is_err());
}

#[test]
fn timestamp_cache_entries_obey_the_shared_budget() {
    let mut cache = CcHeaderScanCache { scans: Default::default(), bytes: 0 };
    cache.insert_timestamp("a".into(), false, CC_HEADER_SCAN_CACHE_BYTES);
    assert_eq!(cache.bytes, 32 << 20);
    cache.insert_timestamp("b".into(), true, 1);
    assert_eq!(cache.bytes, 1);
    assert_eq!(cache.scans.len(), 1);
    assert!(matches!(cache.scans.get("b"), Some(CcCachedHeaderScan::Timestamp(true))));
    cache.insert("b".into(), std::sync::Arc::new(CcHeaderAnalysis {
        probes: None,
        timestamp: cc_timestamp_scan_record("b", true),
    }), 1, CC_HEADER_SCAN_CACHE_BYTES);
    assert_eq!(cache.bytes, 1);
    assert!(matches!(cache.scans.get("b"), Some(CcCachedHeaderScan::Parsed(_))));
}

#[test]
fn timestamp_analysis_survives_a_fresh_hasher_without_reading_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unique-timestamp-negative.h");
    fs::write(&path, format!("/* {} */\n#define STAMP 42\n", dir.path().display())).unwrap();
    let paths = [path.clone()];
    let db = dir.path().join("index.sqlite");
    let first = crate::cache_key::FileHasher::persistent(&db);
    assert!(!cc_timestamp_inputs_sensitive(&paths, Some(&first)).unwrap());
    let content = first.cc_content_hashes(&paths).unwrap().pop().unwrap();
    cc_header_scan_cache().lock().unwrap().scans.remove(&content);
    let warm = crate::cache_key::FileHasher::persistent(&db);
    warm.hash(&path).unwrap();
    let hashed = warm.stats().bytes_hashed;
    fs::rename(&path, dir.path().join("hidden.h")).unwrap();
    assert!(!cc_timestamp_inputs_sensitive(&paths, Some(&warm)).unwrap());
    assert_eq!(warm.stats().bytes_hashed, hashed);
    assert!(!cc_timestamp_inputs_sensitive(&[], Some(&warm)).unwrap());
    assert!(cc_timestamp_inputs_sensitive(&paths, None).is_err());
}

#[test]
fn timestamp_analysis_repairs_corrupt_records_and_observes_new_contents() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stamp.h");
    fs::write(&path, format!("/* {} */\n#define STAMP __TIMESTAMP__\n", dir.path().display())).unwrap();
    let paths = [path.clone()];
    let db = dir.path().join("index.sqlite");
    let hasher = crate::cache_key::FileHasher::persistent(&db);
    let corrupt = CcHeaderAnalysis {
        probes: None,
        timestamp: cc_timestamp_scan_record(&"0".repeat(64), false),
    };
    hasher.cc_header_scans(&paths, CC_HEADER_SCAN_VERSION, &|path| {
        Ok((crate::cache_key::hash_file(path)?, deser_json::to_string(&corrupt)?))
    }).unwrap();
    assert!(cc_timestamp_inputs_sensitive(&paths, Some(&hasher)).unwrap());
    fs::write(&path, "#define STAMP 42\n").unwrap();
    let fresh = crate::cache_key::FileHasher::persistent(&db);
    assert!(!cc_timestamp_inputs_sensitive(&paths, Some(&fresh)).unwrap());
    fs::write(&path, "#define STAMP __TIMESTAMP__\n").unwrap();
    let changed = crate::cache_key::FileHasher::persistent(&db);
    assert!(cc_timestamp_inputs_sensitive(&paths, Some(&changed)).unwrap());
}

#[cfg(unix)]
#[test]
fn timestamp_touch_changes_cc_cache_key_with_unchanged_contents() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("unit.c");
    fs::write(&source, "const char *stamp = __TIMESTAMP__;\n").unwrap();
    let fake_cc = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_cc_constant_output.sh");
    let env = InvocationEnv::from_parts(
        [("SOURCE_DATE_EPOCH", "0")],
        Some(dir.path().to_owned()),
        None,
        dir.path().to_owned(),
    );
    let parsed = CcArgs::parse_for(
        &[fake_cc.to_string_lossy().into_owned(), "-c".into(), source.to_string_lossy().into_owned()],
        &env,
    ).unwrap();
    let compiler = CcCompiler::new();
    let normalizer = crate::path_normalizer::PathNormalizer::empty();
    let cache = dir.path().join("cache");
    let key = || {
        let file_hasher = crate::cache_key::FileHasher::new();
        let ctx = KeyCtx {
            invocation_env: &env, file_hasher: &file_hasher, path_normalizer: &normalizer,
            cache_dir: &cache, key_salt: None, key_env_vars: &[],
            extra_inputs_digest: None, build_script_inputs_digest: None,
        };
        compiler.key_for_test(&parsed, &ctx)
    };
    let first = key();
    assert_eq!(first, key());
    fs::File::open(&source).unwrap().set_modified(
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
    ).unwrap();
    assert_ne!(first, key(), "content-only keys lose GCC's timestamp expansion");
}

/// A recorded name has to come back as the path this checkout uses, and
/// the memo key must not move when only the checkout root does.
#[test]
fn cc_memo_paths_map_out_and_back_across_checkouts() {
    let maps = vec![
        CcPrefixMap {
            from: "/work/clone-a".to_string(),
            to: "/kache/root".to_string(),
        },
        CcPrefixMap {
            from: "/work/clone-a/build".to_string(),
            to: "/kache/build".to_string(),
        },
    ];
    assert_eq!(
        cc_mapped_path(Path::new("/work/clone-a/src/a.h"), &maps),
        "/kache/root/src/a.h"
    );
    // The longer source wins, as it does for the expansion.
    assert_eq!(
        cc_mapped_path(Path::new("/work/clone-a/build/gen.h"), &maps),
        "/kache/build/gen.h"
    );

    let other = vec![
        CcPrefixMap {
            from: "/work/clone-b".to_string(),
            to: "/kache/root".to_string(),
        },
        CcPrefixMap {
            from: "/work/clone-b/build".to_string(),
            to: "/kache/build".to_string(),
        },
    ];
    assert_eq!(
        cc_unmapped_path_candidates("/kache/root/src/a.h", &other),
        vec![PathBuf::from("/work/clone-b/src/a.h")],
        "a name recorded in one checkout resolves into the other"
    );
    assert_eq!(
        cc_unmapped_path_candidates("/kache/build/gen.h", &other),
        vec![PathBuf::from("/work/clone-b/build/gen.h")]
    );

    // Two roots behind one sentinel: both are offered, most specific
    // first, and the caller settles it by content.
    let shared = vec![
        CcPrefixMap {
            from: "/work/one".to_string(),
            to: "/kache/root".to_string(),
        },
        CcPrefixMap {
            from: "/elsewhere/two".to_string(),
            to: "/kache/root".to_string(),
        },
    ];
    assert_eq!(
        cc_unmapped_path_candidates("/kache/root/h.h", &shared),
        vec![
            PathBuf::from("/work/one/h.h"),
            PathBuf::from("/elsewhere/two/h.h")
        ]
    );

    // An unmapped absolute path is its own answer; a relative name that
    // matches no sentinel has none.
    let system_header = "/usr/include/stdio.h";
    assert!(Path::new(system_header).is_absolute());
    assert_eq!(
        cc_unmapped_path_candidates(system_header, &other),
        vec![PathBuf::from(system_header)]
    );
    assert!(cc_unmapped_path_candidates("relative/h.h", &other).is_empty());

    // A half-empty map contributes nothing. Either side empty and the
    // inverse is meaningless: an empty target matches every name and
    // would graft the source onto all of them, an empty source would
    // strip the name down to a relative path. Both must be dropped, so
    // the filter needs both conditions.
    let half_empty = vec![
        CcPrefixMap {
            from: "/work/one".to_string(),
            to: String::new(),
        },
        CcPrefixMap {
            from: String::new(),
            to: "/kache/root".to_string(),
        },
    ];
    // Neither half-empty map may contribute. The sentinel spelling is not
    // absolute on Windows, so assert the shared property: no candidate
    // ever comes from a map with an empty side.
    assert!(
        !cc_unmapped_path_candidates("/kache/root/h.h", &half_empty)
            .iter()
            .any(|candidate| candidate.starts_with("/work/one")),
        "an empty target must not graft its source onto every name"
    );
    assert!(
        cc_unmapped_path_candidates("relative/h.h", &half_empty).is_empty(),
        "an empty source must not strip a name down to a relative path"
    );
}

/// Two grammars compile `src/parser.c` with the same flags from crate
/// directories that map to the same sentinel; only the bytes tell them
/// apart, and the memo key must too.
#[test]
fn cc_preprocess_memo_key_follows_the_source_content() {
    let _lock = crate::test_support::process_state_test_lock();
    let compiler = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("parser.c");
    let parsed = CcArgs::parse(&[
        compiler,
        "-c".to_string(),
        source.to_string_lossy().into_owned(),
    ])
    .unwrap();
    let key = || cc_preprocess_memo_key(&parsed, &[], "test compiler version").unwrap();
    std::fs::write(&source, "int grammar = 1;\n").unwrap();
    let one = key();
    assert_eq!(one, key(), "the same bytes key the same");
    std::fs::write(&source, "int grammar = 2;\n").unwrap();
    assert_ne!(one, key(), "different bytes must not share a memo");
    std::fs::remove_file(&source).unwrap();
    let missing = key();
    assert_ne!(missing, one);
    assert_eq!(missing, key(), "an unreadable source still keys, stably");
}

/// The bulk skip to candidate bytes must map exactly what the byte loop
/// mapped: prefixes at the start, adjacent, at the end, and absent.
#[test]
fn apply_cc_prefix_maps_to_bytes_skips_without_missing_a_prefix() {
    let maps = vec![
        CcPrefixMap {
            from: "/work/one".to_string(),
            to: "/kache/root".to_string(),
        },
        CcPrefixMap {
            from: "/work/one/out".to_string(),
            to: "/kache/out".to_string(),
        },
    ];
    let cases: [(&[u8], &[u8]); 5] = [
        (b"/work/one/a.h", b"/kache/root/a.h"),
        (
            b"x /work/one/out/y /work/one",
            b"x /kache/out/y /kache/root",
        ),
        (b"no maps here / at all", b"no maps here / at all"),
        (b"", b""),
        (b"//work/one//work/one", b"//kache/root//kache/root"),
    ];
    for (input, expected) in cases {
        assert_eq!(
            apply_cc_prefix_maps_to_bytes(input.to_vec(), &maps),
            expected.to_vec(),
            "{}",
            String::from_utf8_lossy(input)
        );
    }
    assert_eq!(
        apply_cc_prefix_maps_to_bytes(b"/work/one".to_vec(), &[]),
        b"/work/one".to_vec(),
        "no maps, no change"
    );
}

#[test]
fn cc_preprocess_memo_key_ignores_only_volatile_environment() {
    let compiler = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let parsed = CcArgs::parse(&[compiler, "-c".to_string(), "memo-source.c".to_string()]).unwrap();
    let baseline = cc_preprocess_memo_key(&parsed, &[], "test compiler version").unwrap();
    let key = |name: &str, value: &str| {
        let mut invocation = parsed.clone();
        invocation.invocation_env.set(name, value);
        cc_preprocess_memo_key(&invocation, &[], "test compiler version").unwrap()
    };
    for (name, value) in [
        ("_", "/usr/bin/whatever"),
        ("OLDPWD", "/somewhere/else"),
        ("SHLVL", "9"),
        ("CARGO_MAKEFLAGS", "-j --jobserver-fds=7,9"),
        ("NUM_JOBS", "13"),
        ("KACHE_CACHE_DIR", "/tmp/some-other-cache"),
        // CI runners mint these per run; a memo keyed on them never hits.
        ("GITHUB_RUN_ID", "1234567890"),
        (
            "GITHUB_ENV",
            "/home/runner/work/_temp/_runner_file_commands/set_env_9a2b",
        ),
        ("ACTIONS_RUNTIME_TOKEN", "eyJ.secret"),
        ("INVOCATION_ID", "7f9d3c"),
        // Cargo `links` metadata for build scripts, spelled like an
        // include variable; the compile sees it only as argv.
        ("DEP_OPENSSL_INCLUDE", "/usr/include"),
        ("DEP_Z_INCLUDE", "/t/debug/build/libz-sys-1/out/include"),
    ] {
        assert_eq!(
            key(name, value),
            baseline,
            "{name} cannot change an expansion and must not change the memo key"
        );
    }

    for (name, value) in [
        ("CPATH", "/opt/extra/include"),
        ("SDKROOT", "/opt/sdk"),
        ("LC_ALL", "C"),
        ("VENDOR_INCLUDE_DIR", "/opt/vendor/include"),
        ("MY_SYSROOT", "/opt/sysroot"),
        ("CFLAGS", "-DEXTRA"),
    ] {
        let changed = key(name, value);
        assert_ne!(
            changed, baseline,
            "{name} can change which headers are found or how they expand and must be keyed"
        );
    }
}

#[test]
fn cc_prefix_maps_empty_for_clang_cl() {
    let cwd = std::path::Path::new("/work/proj");
    let cl = CcArgs::parse(&s(&["clang-cl", "-c", "/work/proj/a.c"])).unwrap();
    assert!(cc_prefix_maps_cfg(&cl, cwd, None, None, &[]).is_empty());
    let gnu = CcArgs::parse(&s(&["gcc", "-c", "/work/proj/a.c"])).unwrap();
    assert!(!cc_prefix_maps_cfg(&gnu, cwd, None, None, &[]).is_empty());
}

/// #299 ("Firefox fails to build sandbox on Windows"): a clang-cl
/// invocation must reach the real compiler with the EXACT argv kache was
/// given — zero injected flags. clang-cl rejects `-ffile-prefix-map` as
/// an unknown argument, so injecting it makes any `-Werror` compile fail.
/// Firefox's `configure` detects `-ffile-reproducible` with a `-Werror`
/// probe run through the compiler wrapper; an injected `-ffile-prefix-map`
/// turned that probe into an error, so `-ffile-reproducible` was reported
/// unsupported and dropped. Without it, `__FILE__` kept mozbuild's
/// forward slashes and chromium's `base\location.cc` `static_assert`
/// failed. clang-cl gets empty prefix maps (#295), so the composed argv
/// (what `execute` spawns) must be byte-identical to the original `rest`.
#[test]
fn clang_cl_invocation_injects_no_flags_issue_299() {
    let cwd = std::path::Path::new("/work/proj");
    let cl = CcArgs::parse(&s(&[
        "clang-cl",
        "-Werror",
        "-ffile-reproducible",
        "-c",
        "/work/proj/a.c",
        "-Foa.obj",
    ]))
    .unwrap();
    let maps = cc_prefix_maps_cfg(&cl, cwd, None, None, &[]);
    assert!(
        maps.is_empty(),
        "clang-cl must get no prefix maps (#295/#299)"
    );
    let composed = compose_cc_args(&cl.rest, file_prefix_map_args(&maps));
    assert_eq!(
        composed, cl.rest,
        "kache must inject nothing into a clang-cl argv, or it poisons \
             `-Werror` compiles/probes (#299); got {composed:?}"
    );
}

/// #300: cc-rs emits `--` before the source on clang-cl, and the
/// clang/clang-cl driver treats everything after `--` as an input
/// file. Appended `-ffile-prefix-map` flags must therefore be spliced
/// in *before* the separator, or the driver counts them as extra
/// source files and fails with "cannot specify '-Fo…' when compiling
/// multiple source files".
#[test]
fn compose_cc_args_splices_appended_flags_before_double_dash() {
    let rest = s(&["-c", "-Fofoo.o", "--", "windows.c"]);
    let appended = s(&["-ffile-prefix-map=/a=<CC_ROOT>"]);
    let out = compose_cc_args(&rest, appended);
    assert_eq!(
        out,
        s(&[
            "-c",
            "-Fofoo.o",
            "-ffile-prefix-map=/a=<CC_ROOT>",
            "--",
            "windows.c"
        ]),
        "appended flags must land before `--`, not after"
    );
}

#[test]
fn compose_cc_args_appends_at_end_without_double_dash() {
    let rest = s(&["-c", "foo.c"]);
    let appended = s(&["-ffile-prefix-map=/a=<CC_ROOT>"]);
    let out = compose_cc_args(&rest, appended);
    assert_eq!(out, s(&["-c", "foo.c", "-ffile-prefix-map=/a=<CC_ROOT>"]));
}

#[test]
fn compose_cc_args_is_identity_when_nothing_appended() {
    let rest = s(&["-c", "-Fofoo.o", "--", "windows.c"]);
    assert_eq!(compose_cc_args(&rest, Vec::new()), rest);
}

#[test]
fn compose_cc_args_splices_before_the_first_double_dash() {
    // Only the first bare `--` is the end-of-options marker; a later
    // `--` is an input. Splicing before the first keeps the injected
    // flags as options regardless of any trailing `--`.
    let rest = s(&["-c", "--", "a.c", "--", "b.c"]);
    let out = compose_cc_args(&rest, s(&["-ffile-prefix-map=/a=<CC_ROOT>"]));
    assert_eq!(
        out,
        s(&[
            "-c",
            "-ffile-prefix-map=/a=<CC_ROOT>",
            "--",
            "a.c",
            "--",
            "b.c"
        ])
    );
}

#[test]
fn compose_cc_args_handles_double_dash_as_first_token() {
    let rest = s(&["--", "a.c"]);
    let out = compose_cc_args(&rest, s(&["-ffile-prefix-map=/a=<CC_ROOT>"]));
    assert_eq!(out, s(&["-ffile-prefix-map=/a=<CC_ROOT>", "--", "a.c"]));
}

#[cfg(unix)]
#[test]
fn preprocess_hash_bails_on_empty_stdout() {
    // `true` ignores args and prints nothing → empty preprocessor
    // output, which the tripwire refuses. (A legitimately empty TU —
    // all comments / all `#if 0` — also lands here; refusing to cache
    // it is a safe non-cache, the conservative trade-off.)
    let parsed = CcArgs::parse(&s(&["true", "-c", "a.c"])).unwrap();
    let err =
        preprocess_hash(&parsed, &[], &crate::cache_key::FileHasher::new(), None).unwrap_err();
    assert!(err.to_string().contains("no output"), "got: {err}");
}

#[test]
fn execute_returns_error_when_compiler_binary_missing() {
    let compiler = CcCompiler::new();
    let parsed = compiler
        .parse(&["this-binary-does-not-exist-pls-fail-1234567890".to_string()])
        .unwrap();
    let result = compiler.execute(&parsed);
    assert!(
        result.is_err(),
        "execute() must return Err when the compiler binary can't be spawned"
    );
}

/// #1004 through the real preprocessor. With the compile's maps on the
/// probe, `__FILE__` stays portable and memoizable, while a `-D` checkout
/// path binds the key to its checkout and is never memoized.
#[cfg(unix)]
#[test]
fn real_probe_separates_file_macro_from_literal_roots() {
    // Tests that swap PATH or SDKROOT hold this lock; the macOS `cc` shim
    // exits 72 if it runs while one of them is mid-change.
    let _lock = crate::test_support::process_state_test_lock();
    let probe = |with_literal: bool| {
        let tree = tempfile::TempDir::new().unwrap();
        let root = tree.path().canonicalize().unwrap();
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        let source = src.join("x.c");
        std::fs::write(
            &source,
            "const char *f(void) { return __FILE__; }\n\
                 #ifdef DATA\nconst char *d(void) { return DATA; }\n#endif\n",
        )
        .unwrap();
        let mut args = vec![
            "cc".to_string(),
            "-c".to_string(),
            source.to_string_lossy().into_owned(),
            "-o".to_string(),
            root.join("x.o").to_string_lossy().into_owned(),
        ];
        if with_literal {
            args.push(format!("-DDATA=\"{}/data\"", root.display()));
        }
        let parsed = CcArgs::parse(&args).unwrap();
        let maps = cc_prefix_maps_for(&parsed, &root);
        let hasher = crate::cache_key::FileHasher::persistent(&root.join("idx.sqlite"));
        let hashed = preprocess_hash(&parsed, &maps, &hasher, None).unwrap();
        (tree, hashed)
    };

    let (_a, portable_a) = probe(false);
    let (_b, portable_b) = probe(false);
    assert!(!portable_a.path_bound && !portable_b.path_bound);
    assert_eq!(
        portable_a.hash, portable_b.hash,
        "__FILE__ must stay portable"
    );
    assert!(
        portable_a
            .fingerprints
            .as_ref()
            .is_some_and(|inputs| !inputs.is_empty()),
        "dependency capture still works with the maps on the probe"
    );

    let (_c, literal_a) = probe(true);
    let (_d, literal_b) = probe(true);
    assert!(literal_a.path_bound && literal_b.path_bound);
    assert_ne!(literal_a.hash, literal_b.hash);
    // Memoised with the path-bound flag: the read-set digest is portable
    // and the key folds the reading checkout's roots, so another checkout
    // taking this memo misses rather than sharing the object.
    assert!(
        literal_a
            .fingerprints
            .as_ref()
            .is_some_and(|inputs| !inputs.is_empty()),
        "the read set is recorded, flagged path-bound"
    );
}

#[test]
fn cc_prefix_maps_derive_common_source_and_build_root() {
    let root = tempfile::TempDir::new().unwrap();
    let src_dir = root.path().join("dom/canvas");
    let obj_dir = root.path().join("obj-kache-bench/dom/canvas");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&obj_dir).unwrap();
    let source = src_dir.join("Unified_cpp_dom_canvas3.cpp");
    std::fs::write(&source, "int x;\n").unwrap();

    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-o",
        "Unified_cpp_dom_canvas3.o",
    ]))
    .unwrap();

    let maps = cc_prefix_maps_for(&parsed, &obj_dir);
    let canonical_root = root
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(
        maps.iter()
            .any(|m| m.from == canonical_root && m.to == CC_ROOT_SENTINEL),
        "expected common root map in {maps:?}"
    );

    let flags = file_prefix_map_args(&maps);
    assert!(
        flags
            .iter()
            .any(|f| f == &format!("-ffile-prefix-map={canonical_root}={CC_ROOT_SENTINEL}")),
        "execute should inject the common-root prefix map, got {flags:?}"
    );
}

#[test]
fn cc_prefix_maps_fall_back_to_distinct_roots_without_common_project_root() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "/opt/kache-src/foo.c", "-o", "foo.o"])).unwrap();
    let maps = cc_prefix_maps_for(&parsed, Path::new("/tmp/kache-build"));

    assert!(
        maps.iter().any(|m| m.to == CC_BUILD_SENTINEL),
        "missing build root map: {maps:?}"
    );
    assert!(
        maps.iter().any(|m| m.to == CC_SOURCE_SENTINEL),
        "missing source root map: {maps:?}"
    );
}

#[test]
fn cc_prefix_maps_keep_shallow_in_tree_relocated_builds_stable() {
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        "/tmp/kache-relocated/src/foo.c",
        "-o",
        "build/foo.o",
    ]))
    .unwrap();
    let maps = cc_prefix_maps_for(&parsed, Path::new("/tmp/kache-relocated"));

    assert!(
        // Compare via `Path` so the separator the platform normalised the
        // build dir to (e.g. `\tmp\kache-relocated` on Windows) still
        // matches the `/`-form fixture.
        maps.iter()
            .any(|m| Path::new(&m.from) == Path::new("/tmp/kache-relocated")
                && m.to == CC_ROOT_SENTINEL),
        "in-tree shallow relocations should use the same root sentinel, got {maps:?}"
    );
}

#[test]
fn cc_prefix_maps_accept_generated_tempdir_common_root() {
    let dir = tempfile::tempdir().unwrap();
    let temp = dir.path().join("client/deep/temp");
    let project = temp.join("project");
    let cwd = project.join("obj");
    let source_parent = project.join("src");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir(&source_parent).unwrap();
    assert!(
        stable_cc_common_root_for(&project, &cwd, &source_parent, &temp),
        "generated temp project roots should be stable common roots"
    );
    assert!(
        !stable_cc_common_root_for(&temp, &cwd, &source_parent, &temp),
        "the temp directory itself is too broad to use as a common root"
    );
    assert!(stable_cc_common_root_for(
        &temp,
        &temp,
        &source_parent,
        &temp
    ));
    assert!(stable_cc_common_root_for(&temp, &cwd, &temp, &temp));
}

#[test]
fn cc_prefix_map_targets_are_absolute_distinct_and_carry_no_sentinel() {
    // #485: cc -ffile-prefix-map targets must be absolute, profiler-resolvable
    // paths (no angle-bracket sentinels), and distinct so they never collide
    // in the hashed target set or the byte substitution.
    let all = [
        CC_ROOT_SENTINEL,
        CC_BUILD_SENTINEL,
        CC_SOURCE_SENTINEL,
        CC_BASE_SENTINEL,
        CC_SDKROOT_SENTINEL,
    ];
    for c in all {
        assert!(c.starts_with('/'), "cc target must be absolute: {c}");
        assert!(
            !c.contains('<') && !c.contains('>'),
            "cc target must not be an angle-bracket sentinel: {c}"
        );
    }
    let uniq: std::collections::HashSet<_> = all.iter().collect();
    assert_eq!(uniq.len(), all.len(), "cc targets must be distinct");
    // CC_BUILD is the resolvable cwd spelling on Linux (Bazel trick).
    #[cfg(target_os = "linux")]
    assert_eq!(CC_BUILD_SENTINEL, "/proc/self/cwd");
    #[cfg(not(target_os = "linux"))]
    assert_eq!(CC_BUILD_SENTINEL, "/kache/cc-build");
}

#[test]
fn apply_cc_prefix_maps_does_not_chain_through_targets() {
    // Regression (codex review): a target written by one map must NOT be
    // re-matched by a later map's source. Pathological inputs exercise the
    // class the old sequential replace was vulnerable to.
    let maps = vec![
        CcPrefixMap {
            from: "/work/build".to_string(),
            to: "/proc/self/cwd".to_string(),
        },
        CcPrefixMap {
            from: "/proc/self".to_string(),
            to: "/kache/base-dir".to_string(),
        },
    ];
    let out = apply_cc_prefix_maps_to_bytes(b"X=/work/build/foo.c".to_vec(), &maps);
    assert_eq!(
        String::from_utf8_lossy(&out),
        "X=/proc/self/cwd/foo.c",
        "the /proc/self map must not rewrite the /proc/self/cwd just emitted"
    );
}

fn clone_root_maps(clone: &str) -> Vec<CcPrefixMap> {
    vec![CcPrefixMap {
        from: format!("/Users/me/work/{clone}"),
        to: CC_ROOT_SENTINEL.to_string(),
    }]
}

/// #1004: a root still spelled out after the probe (a `-D` value, a string
/// in a generated header) lands in the object verbatim, so two checkouts
/// must not share the key. The same checkout still does.
#[test]
fn expansion_with_a_literal_root_binds_the_key_to_the_checkout() {
    let expansion = |clone: &str| {
        format!(r#"const char *d(void) {{ return "/Users/me/work/{clone}/data"; }}"#).into_bytes()
    };
    let a = hash_cc_expansion(expansion("clone-a"), &clone_root_maps("clone-a"));
    let b = hash_cc_expansion(expansion("clone-b"), &clone_root_maps("clone-b"));
    assert!(a.path_bound && b.path_bound);
    assert_ne!(a.hash, b.hash, "another checkout must not share the key");
    assert_eq!(
        a,
        hash_cc_expansion(expansion("clone-a"), &clone_root_maps("clone-a")),
        "the same checkout keeps its key"
    );
}

/// A bound key skips the object scan, so it must separate checkouts even
/// when the expansion names only a root they share. Here both expansions
/// spell the same configured base dir and are byte-identical.
#[test]
fn bound_expansion_folds_every_root_not_only_the_one_it_names() {
    let maps = |clone: &str| {
        let mut maps = clone_root_maps(clone);
        maps.push(CcPrefixMap {
            from: "/opt/shared".to_string(),
            to: "/kache/base-dir-0".to_string(),
        });
        maps
    };
    let expansion = br#"const char *s = "/opt/shared/data";"#.to_vec();
    let a = hash_cc_expansion(expansion.clone(), &maps("clone-a"));
    let b = hash_cc_expansion(expansion, &maps("clone-b"));
    assert!(a.path_bound && b.path_bound);
    assert_ne!(a.hash, b.hash);
}

/// The probe runs with the compile's maps, so `__FILE__` arrives as the
/// sentinel. Such an expansion stays portable and hashes as it always did.
#[test]
fn expansion_without_raw_roots_stays_portable() {
    let expansion = format!(r#"const char *f = "{CC_ROOT_SENTINEL}/src/x.c";"#).into_bytes();
    let a = hash_cc_expansion(expansion.clone(), &clone_root_maps("clone-a"));
    let b = hash_cc_expansion(expansion.clone(), &clone_root_maps("clone-b"));
    assert!(!a.path_bound);
    assert_eq!(a, b);
    assert_eq!(a.hash, blake3::hash(&expansion).to_hex().to_string());
}

/// #1004 safety net: a raw root in an object stored under a portable key
/// would reach every checkout. Only a checkout-bound key may hold one.
#[test]
fn store_gate_keeps_raw_roots_out_of_portable_keys() {
    let never = || -> Option<std::io::Result<bool>> { panic!("scanned without a need") };
    assert_eq!(cc_unsafe_to_store(true, false, never), None);
    assert_eq!(cc_unsafe_to_store(false, true, never), None);
    let no_object = cc_unsafe_to_store(false, false, || None).unwrap();
    assert!(no_object.contains("no object"), "{no_object}");
    assert_eq!(cc_unsafe_to_store(false, false, || Some(Ok(false))), None);
    let embeds = cc_unsafe_to_store(false, false, || Some(Ok(true))).unwrap();
    assert!(embeds.contains("embeds a checkout root"), "{embeds}");
    let unreadable =
        cc_unsafe_to_store(false, false, || Some(Err(std::io::Error::other("gone")))).unwrap();
    assert!(
        unreadable.contains("could not be read") && unreadable.contains("gone"),
        "{unreadable}"
    );
}

#[test]
fn object_root_check_reads_the_object() {
    let dir = tempfile::tempdir().unwrap();
    let maps = clone_root_maps("clone-a");
    let dirty = dir.path().join("dirty.o");
    std::fs::write(&dirty, b"\x7fELF\0/Users/me/work/clone-a/data\0").unwrap();
    let clean = dir.path().join("clean.o");
    std::fs::write(&clean, format!("\x7fELF\0{CC_ROOT_SENTINEL}/data\0")).unwrap();
    assert!(cc_object_embeds_mapped_root(&dirty, &maps).unwrap());
    assert!(!cc_object_embeds_mapped_root(&clean, &maps).unwrap());
    assert!(cc_object_embeds_mapped_root(&dir.path().join("missing.o"), &maps).is_err());
}

#[test]
fn assembler_directive_operands_at_buffer_edges() {
    for text in [b"".as_slice(), b".", b".incbi"] {
        assert_eq!(cc_directive_operands(text, b".incbin").next(), None);
    }
    assert_eq!(cc_directive_operands(b".incbin", b".incbin").collect::<Vec<_>>(), [b"".as_slice()]);
    assert_eq!(cc_directive_operands(b"end.InCbIn", b".incbin").collect::<Vec<_>>(), [b"".as_slice()]);
    assert_eq!(
        cc_directive_operands(b".INCBIN\t\"p\"\r\n", b".incbin").collect::<Vec<_>>(),
        [b"\t\"p\"\r\n".as_slice()]
    );
    assert_eq!(
        cc_directive_operands(b".incbin\n.InCbIn", b".incbin").collect::<Vec<_>>(),
        [b"\n.InCbIn".as_slice(), b""]
    );
}

#[test]
fn assembler_directive_operands_keep_embedded_dots_and_ascii_boundaries() {
    assert_eq!(
        cc_directive_operands(b"opts.include(\"x\")", b".include").collect::<Vec<_>>(),
        [b"(\"x\")".as_slice()]
    );
    assert_eq!(
        cc_directive_operands(br#"".include \"p\"""#, b".include").collect::<Vec<_>>(),
        [br#" \"p\"""#.as_slice()]
    );
    assert_eq!(cc_directive_operands(b"..include", b".include").collect::<Vec<_>>(), [b"".as_slice()]);
    assert_eq!(cc_directive_operands(b".includes .include_ .include0", b".include").next(), None);
    assert_eq!(cc_directive_operands(b".include\xff", b".include").next(), Some(b"\xff".as_slice()));
}

#[test]
fn assembler_directives_preserve_crlf_and_operand_rules() {
    for (text, expected) in [
        (".InCbIn\t\"p\"\r\n", Some(".incbin")),
        (".include\"p\"\r\n", Some(".include")),
        (".include\r\n\"p\"", None),
        (".include \t\r\n\"p\"", None),
        (".include", None),
        ("opts.include(\"x\");\r\n", None),
        (".MACRO emit\r\n.ENDM\r\n", Some(".macro")),
        (".macro\r\n", None),
        (".ALTMACRO", Some(".altmacro")),
        (".altmacro\r\n", Some(".altmacro")),
    ] {
        assert_eq!(cc_assembler_hidden_input(text.as_bytes()), expected, "{text:?}");
    }
}

/// #1015: files the assembler reads never reach a depfile, so a TU that
/// reads one, or defines a macro that could build such a directive, must
/// not be cached. Look-alikes must not cost C++ TUs.
#[test]
fn assembler_file_reads_and_macros_are_refused() {
    let found = |text: &str| cc_assembler_hidden_input(text.as_bytes());
    assert_eq!(found(".incbin \"payload.bin\"\n"), Some(".incbin"));
    assert_eq!(found("\t.INCBIN\t\"payload.bin\""), Some(".incbin"));
    assert_eq!(
        found(r#"__asm__(".incbin \"payload.bin\"\n");"#),
        Some(".incbin")
    );
    assert_eq!(found(".macro blob f\n.incbin \\f\n.endm"), Some(".incbin"));
    assert_eq!(found(".include \"macros.s\""), Some(".include"));
    assert_eq!(found(".include\"macros.s\""), Some(".include"));

    assert_eq!(found("opts.include(\"x\");"), None);
    assert_eq!(found("cfg.include = \"x\";"), None);
    assert_eq!(found(".includes \"x\""), None);
    assert_eq!(found(".incbin_data \"x\""), None);
    assert_eq!(found("int x = 1;"), None);
    assert_eq!(found("end.incbin"), None, "no operand");

    // Macro facilities can assemble a file directive from arguments.
    assert_eq!(
        found(".macro emit op, file\n.\\op \"\\file\"\n.endm\nemit incbin, p.bin"),
        Some(".macro")
    );
    assert_eq!(
        found(".irp op, incbin\n.\\op \"p.bin\"\n.endr"),
        Some(".irp")
    );
    assert_eq!(found("\t.IRPC c, ab\n.endr"), Some(".irpc"));
    assert_eq!(found(r#"__asm__(".macro emit\n.endm\n");"#), Some(".macro"));
    assert_eq!(found(".macros x"), None);
    assert_eq!(found("cfg.macro(x);"), None);
    assert_eq!(found(".endm"), None);

    // `.rept` bodies take `\()`, which splits a directive name in two.
    assert_eq!(
        found(".rept 1\n.inc\\()bin \"p.bin\"\n.endr"),
        Some(".rept")
    );
    assert_eq!(
        found(".rept(1)\n.inc\\()bin \"p.bin\"\n.endr"),
        Some(r"\()"),
        "an opening without a blank is caught by its closing"
    );
    assert_eq!(found(".macro\temit\n\\()\n.ENDM"), Some(".macro"));
    assert_eq!(found(".inc\\()bin \"p.bin\""), None, "outside a body the separator is literal text");
    assert_eq!(
        found(r#"static const char* spec = ".[\\()*+?{|^$";"#),
        None,
        "libstdc++ <regex> spells the separator in an ordinary string"
    );
    assert_eq!(found(".altmacro\n"), Some(".altmacro"));
    assert_eq!(found(".altmacro_x"), None);

    // The compiler joins and decodes C strings after preprocessing.
    assert_eq!(
        found(r#"__asm__(".inc" "bin \"p.bin\"");"#),
        Some(".incbin")
    );
    assert_eq!(
        found(r#"__asm__(".inc\x62in \"p.bin\"");"#),
        Some(".incbin")
    );
    assert_eq!(found("void f() { asm((text())); }"), Some("asm((...))"));
}

/// C23 delimited escapes survive `-E` as written, so only the string
/// reader can see that `\x{2e}incbin` is `.incbin`.
#[cfg(unix)]
#[test]
fn real_probe_refuses_a_directive_behind_a_delimited_escape() {
    let _lock = crate::test_support::process_state_test_lock();
    let dir = tempfile::TempDir::new().unwrap();
    let source = dir.path().join("delimited.c");
    std::fs::write(
        &source,
        "__asm__(\"\\x{2e}incbin \\\"payload.bin\\\"\\n\");\n",
    )
    .unwrap();
    let parsed = CcArgs::parse(&s(&["cc", "-c", source.to_str().unwrap(), "-o", "out.o"])).unwrap();
    let refused = preprocess_hash(&parsed, &[], &crate::cache_key::FileHasher::new(), None)
        .unwrap_err()
        .to_string();
    assert!(refused.contains(".incbin"), "{refused}");
}

/// #1015: an `asm` string hides a directive from a plain text search when
/// it is split across literals or spelled with escapes. Read it the way
/// the compiler does, without letting quotes in other tokens desync it.
#[test]
fn string_literals_are_read_as_the_compiler_reads_them() {
    let text = |src: &str| String::from_utf8(cc_string_literals(src.as_bytes()).text).unwrap();
    assert_eq!(text(r#"x(".inc" "bin \"p\"");"#), "\n.incbin \"p\"");
    assert_eq!(text(r#"".inc\x62in""#), "\n.incbin");
    assert_eq!(text(r#"".inc\142in""#), "\n.incbin");
    assert_eq!(text(r#"".incbin""#), "\n.incbin");
    assert_eq!(text(r#"".inc\U00000062in""#), "\n.incbin");
    assert_eq!(text(r#""a\tb\nc\rd\\e\"""#), "\na\tb\nc d\\e\"");
    assert_eq!(text(r#"u8".in" L"cbin""#), "\n.incbin");
    assert_eq!(text(r#"R"x(.inc\x62in ")x""#), "\n.inc\\x62in \"");
    // A raw delimiter has at most 16 characters and no blank, backslash,
    // parenthesis or quote. Otherwise `R` is a word and a plain string follows.
    assert_eq!(text("R\"abc"), "\nabc");
    assert_eq!(text(r#"R"0123456789abcdef(x)0123456789abcdef""#), "\nx");
    assert_eq!(
        text(r#"R"0123456789abcdefg(x)0123456789abcdefg""#),
        "\n0123456789abcdefg(x)0123456789abcdefg"
    );
    assert_eq!(text(r#"R"a b(x)a b""#), "\na b(x)a b");
    assert_eq!(text(r#"R"a\b(x)a\b""#), "\na (x)a ");
    assert_eq!(text(r#"R"a)(x)a)""#), "\na)(x)a)");
    // A named escape can spell any letter; it is flagged, not decoded.
    let named = cc_string_literals(br#"__asm__(".inc\N{LATIN SMALL LETTER B}in \"p\"");"#);
    assert!(named.named_escape);
    assert_eq!(String::from_utf8(named.text).unwrap(), "\n.incin \"p\"");
    assert!(!cc_string_literals(br#"s = "\\N{x}";"#).named_escape);
    assert!(!cc_string_literals(br#"s = "\N";"#).named_escape);
    assert_eq!(
        cc_assembler_hidden_input(br#"__asm__(".inc\N{LATIN SMALL LETTER B}in \"p\"");"#),
        Some(r"\N{...}")
    );
    assert_eq!(text("\"cut\nx = \"ok\""), "\ncut\nok");
    // Literals separated by code are separate runs.
    assert_eq!(text(r#"f(".inc"); g("bin");"#), "\n.inc\nbin");
    // A quote in a character literal or a number does not open a string.
    assert_eq!(text(r#"char q = '"'; int n = 1'000; s = "ok";"#), "\nok");
    assert_eq!(text(r#"c = '\''; w = L'a'; s = "ok";"#), "\nok");

    // C23 and C++23 delimited escapes.
    assert_eq!(text(r#"".inc\x{62}in""#), "\n.incbin");
    assert_eq!(text(r#"".inc\o{142}in""#), "\n.incbin");
    assert_eq!(text(r#"".inc\u{62}in""#), "\n.incbin");
    assert_eq!(text(r#"".inc\x{62in""#), "\n.incbin", "no closing brace");
    assert_eq!(text(r#""\o""#), "\no");
    assert_eq!(
        cc_assembler_hidden_input(br#"__asm__("\x{2e}incbin \"p\"");"#),
        Some(".incbin")
    );

    // A comment is a blank: literals around it join, and a quote inside
    // it does not open a string. Division is not a comment.
    assert_eq!(text("\"a\" /* \" */ \"b\""), "\nab");
    assert_eq!(text("// \"x\n\"ok\""), "\nok");
    assert_eq!(text("x = 1 / 2; s = \"ok\";"), "\nok");
    assert_eq!(text("/* \"x"), "");
    // `/*/` does not close the comment it opens.
    assert_eq!(text(r#"/*/ "x" */ s = "ok";"#), "\nok");
    // A raw string ends exactly after its delimiter: an adjacent literal
    // still joins it.
    assert_eq!(text(r#"s = R"ab(xyz)ab" "k";"#), "\nxyzk");
    // `R` before a blank is a word, even with `x(` after it.
    assert_eq!(text(r#"R x(y); s = "ok";"#), "\nok");
    // A quote after a digit separates digits only when a digit follows.
    assert_eq!(text(r#"x = 1'"'; s = "ok";"#), "\nok");
    // An escape in a character literal skips exactly two bytes.
    assert_eq!(text(r#"'\'' "ok""#), "\nok");
    // `\u{...}` is a code point, `\x{...}` a byte.
    assert_eq!(cc_string_literals(br#""\u{e9}""#).text, b"\n\xc3\xa9");
    assert_eq!(cc_string_literals(br#""\x{e9}""#).text, b"\n\xe9");
    assert_eq!(
        cc_assembler_hidden_input(b"/* \" */ asm(\".inc\" \"bin \\\"p\\\"\");"),
        Some(".incbin")
    );
}

/// Clang accepts a constant expression as the `asm` text, which can build
/// any directive. Written strings, symbol labels and plain words pass.
#[test]
fn asm_with_a_computed_string_is_refused() {
    let computed = |src: &str| cc_string_literals(src.as_bytes()).computed_asm;
    assert!(computed("void f() { asm((s())); }"));
    assert!(computed("__asm__ __volatile__ ( text );"));
    assert!(!computed(r#"asm volatile goto ("jmp %l0" :::: out);"#));
    assert!(!computed(r#"extern int f(void) __asm("_" "f");"#));
    assert!(!computed(r#"__asm__(R"(nop)");"#));
    assert!(!computed(r#"__asm(u8"nop");"#));
    assert!(!computed("int asm = 1; myasm(x);"));
    // A comment inside `asm(...)` is a blank, not the text.
    assert!(computed("asm(/* c */ x);"));
    assert!(!computed(r#"asm(/* c */ "nop");"#));
    assert!(!computed(
        r#"asm(/* why */ "nop"); asm volatile // why
            ("nop");"#
    ));
}

/// #1015 through the real preprocessor: assembly and inline `asm` that
/// `.incbin` a file are refused; assembly that reads nothing is still keyed.
#[cfg(unix)]
#[test]
fn real_probe_refuses_sources_that_incbin_a_file() {
    // Tests that swap PATH or SDKROOT hold this lock; the macOS `cc` shim
    // exits 72 if it runs while one of them is mid-change.
    let _lock = crate::test_support::process_state_test_lock();
    let dir = tempfile::TempDir::new().unwrap();
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    };
    std::fs::write(dir.path().join("payload.bin"), "one").unwrap();
    let probe = |source: String| {
        let parsed = CcArgs::parse(&s(&["cc", "-c", source.as_str(), "-o", "out.o"])).unwrap();
        preprocess_hash(&parsed, &[], &crate::cache_key::FileHasher::new(), None)
    };

    let asm = write(
        "blob.S",
        ".globl payload\npayload:\n.incbin \"payload.bin\"\n",
    );
    let refused = probe(asm).unwrap_err().to_string();
    assert!(refused.contains(".incbin"), "{refused}");

    let inline = write("inline.c", "__asm__(\".incbin \\\"payload.bin\\\"\\n\");\n");
    let refused = probe(inline).unwrap_err().to_string();
    assert!(refused.contains(".incbin"), "{refused}");

    let generated = write(
        "macro.S",
        ".macro emit op, file\n.\\op \"\\file\"\n.endm\nemit incbin, payload.bin\n",
    );
    let refused = probe(generated).unwrap_err().to_string();
    assert!(refused.contains(".macro"), "{refused}");

    let repeated = write("rept.S", ".rept 1\n.inc\\()bin \"payload.bin\"\n.endr\n");
    let refused = probe(repeated).unwrap_err().to_string();
    assert!(refused.contains(".rept"), "{refused}");

    let split = write(
        "split.c",
        "__asm__(\".inc\" \"bin \\\"payload.bin\\\"\\n\");\n",
    );
    let refused = probe(split).unwrap_err().to_string();
    assert!(refused.contains(".incbin"), "{refused}");

    let escaped = write(
        "escaped.c",
        "__asm__(\".inc\\x62in \\\"payload.bin\\\"\\n\");\n",
    );
    let refused = probe(escaped).unwrap_err().to_string();
    assert!(refused.contains(".incbin"), "{refused}");

    let plain = write("plain.S", ".globl answer\nanswer:\n.byte 42\n");
    assert!(probe(plain).is_ok());
}

#[test]
fn object_scan_finds_raw_roots_the_token_mapper_skips() {
    let maps = clone_root_maps("clone-a");
    assert!(bytes_embed_mapped_root(
        b"\0\0/Users/me/work/clone-a/data\0",
        &maps
    ));
    let other = format!("\0{CC_ROOT_SENTINEL}/data\0/Users/me/work/clone-b\0");
    assert!(!bytes_embed_mapped_root(other.as_bytes(), &maps));
    assert!(
        !bytes_embed_mapped_root(b"/Users/me/work/clone-", &maps),
        "a prefix of the root is not the root"
    );

    // A configured base dir maps only at token starts, and NUL is not one.
    // The scan must still see it, or the object would be stored.
    let configured = vec![CcPrefixMap {
        from: "/base".to_string(),
        to: "/kache/base-dir-0".to_string(),
    }];
    let object = b"x\0/base/data\0".to_vec();
    assert_eq!(
        apply_cc_prefix_maps_to_bytes(object.clone(), &configured),
        object
    );
    assert!(bytes_embed_mapped_root(&object, &configured));

    let empty = vec![CcPrefixMap {
        from: String::new(),
        to: CC_ROOT_SENTINEL.to_string(),
    }];
    assert!(!bytes_embed_mapped_root(b"anything", &empty));
}

#[test]
fn cc_prefix_maps_normalize_preprocessor_bytes() {
    let maps = vec![CcPrefixMap {
        from: "/Users/me/work/clone-a".to_string(),
        to: CC_ROOT_SENTINEL.to_string(),
    }];
    let input = br#"assert_fail("/Users/me/work/clone-a/obj/dist/include/fmt/format.h")"#;
    let normalized = apply_cc_prefix_maps_to_bytes(input.to_vec(), &maps);

    assert_eq!(
        std::str::from_utf8(&normalized).unwrap(),
        format!(r#"assert_fail("{CC_ROOT_SENTINEL}/obj/dist/include/fmt/format.h")"#)
    );
}

/// Resolved `-###` tokens carry absolute build paths (here a `-D`
/// define pointing at a branding asset, like Firefox's `FIREFOX_ICO`).
/// The cc key now normalizes them through the per-build prefix maps, so
/// the SAME token built at two different paths hashes identically —
/// the cross-clone / cross-machine portability fix (v12). Previously
/// the tokens were hashed raw and diverged with the build directory.
#[test]
fn resolved_tokens_normalize_identically_across_build_paths() {
    let tok = |clone: &str| {
        format!(r#"FIREFOX_ICO="/Users/me/work/{clone}/browser/branding/firefox.ico""#).into_bytes()
    };
    let maps_for = |clone: &str| {
        vec![CcPrefixMap {
            from: format!("/Users/me/work/{clone}"),
            to: CC_ROOT_SENTINEL.to_string(),
        }]
    };

    let a = apply_cc_prefix_maps_to_bytes(tok("clone-a"), &maps_for("clone-a"));
    let b = apply_cc_prefix_maps_to_bytes(tok("clone-b"), &maps_for("clone-b"));

    assert_eq!(
        a, b,
        "the same resolved token at different build paths must normalize identically"
    );
    assert_eq!(
        std::str::from_utf8(&a).unwrap(),
        format!(r#"FIREFOX_ICO="{CC_ROOT_SENTINEL}/browser/branding/firefox.ico""#)
    );
}

/// The objdir cross-checkout fix (v13). An objdir-generated TU compiles
/// a source that lives IN the build dir, so cwd == source-dir and the
/// (cwd, source) derivation collapses to a narrow objdir subdir. The
/// `-I` include dirs span the repo, so folding them in lifts the root
/// back to the project root — which is what `__FILE__` / preprocessor
/// paths into `dist/include` and the source tree need to normalize.
#[test]
fn cc_prefix_maps_broaden_to_repo_root_via_includes_for_objdir_tus() {
    let root = tempfile::TempDir::new().unwrap();
    let obj_dir = root.path().join("obj-kache-bench/xpcom/components");
    let inc_dir = root.path().join("xpcom/components");
    std::fs::create_dir_all(&obj_dir).unwrap();
    std::fs::create_dir_all(&inc_dir).unwrap();
    // The generated TU lives in the objdir, so cwd ≈ its own dir.
    let source = obj_dir.join("StaticComponents.cpp");
    std::fs::write(&source, "int x;\n").unwrap();

    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        inc_dir.to_str().unwrap(), // in-tree → lifts the root to the repo
        "-I",
        "/usr/include", // out-of-tree → common ancestor is `/` → dropped
        "-o",
        "StaticComponents.o",
    ]))
    .unwrap();

    let maps = cc_prefix_maps_for(&parsed, &obj_dir);
    let canonical_root = root
        .path()
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(
        maps.iter()
            .any(|m| m.from == canonical_root && m.to == CC_ROOT_SENTINEL),
        "include-folding must derive the repo root for objdir TUs, got {maps:?}"
    );
    // A system `-I` must never widen the root to the filesystem root.
    assert!(
        !maps.iter().any(|m| m.from == "/"),
        "out-of-tree includes must not add a `/` root, got {maps:?}"
    );
}

/// `KACHE_BASE_DIR` (the ccache `CCACHE_BASEDIR` analog) is an explicit
/// override: whatever path the user names is stripped to `<CC_BASE>`,
/// independent of the auto-derived roots.
#[test]
fn cc_prefix_maps_cfg_maps_explicit_base_dir_to_base_sentinel() {
    let parsed =
        CcArgs::parse(&s(&["cc", "-c", "/work/checkout/src/foo.c", "-o", "foo.o"])).unwrap();
    let cwd = Path::new("/work/checkout");
    // `/work` is the common parent of many checkouts (the canonical
    // CCACHE_BASEDIR shape), above what the auto-derivation would pick.
    let maps = cc_prefix_maps_cfg(&parsed, cwd, Some(Path::new("/work")), None, &[]);
    assert!(
        maps.iter()
            .any(|m| m.from == "/work" && m.to == CC_BASE_SENTINEL),
        "explicit KACHE_BASE_DIR must map to the base sentinel, got {maps:?}"
    );
}

#[test]
fn cc_configured_base_dirs_are_distinct_order_independent_and_longest_first() {
    let dir = tempfile::TempDir::new().unwrap();
    let parent = dir.path().join("container");
    let child = parent.join("work");
    std::fs::create_dir_all(&child).unwrap();
    let source = child.join("src/foo.c");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&["cc", "-c", source.to_str().unwrap(), "-o", "foo.o"])).unwrap();
    let parent_cfg = parent.to_string_lossy().into_owned();
    let child_cfg = child.to_string_lossy().into_owned();

    let forward = cc_prefix_maps_cfg(
        &parsed,
        &child,
        None,
        None,
        &[parent_cfg.clone(), child_cfg.clone()],
    );
    let reverse = cc_prefix_maps_cfg(&parsed, &child, None, None, &[child_cfg, parent_cfg]);
    let input = format!("{}/include/generated.h", child.display()).into_bytes();
    let normalized_forward = apply_cc_prefix_maps_to_bytes(input.clone(), &forward);
    let normalized_reverse = apply_cc_prefix_maps_to_bytes(input, &reverse);

    assert_eq!(normalized_forward, normalized_reverse);
    assert_eq!(
        String::from_utf8(normalized_forward).unwrap(),
        format!(
            "{}/include/generated.h",
            crate::path_normalizer::configured_base_dir_target(1)
        )
    );
    assert!(
        forward
            .iter()
            .any(|map| map.to == crate::path_normalizer::configured_base_dir_target(0))
    );
    assert!(
        forward
            .iter()
            .any(|map| map.to == crate::path_normalizer::configured_base_dir_target(1))
    );
}

#[test]
fn cc_configured_base_dir_matches_compiler_raw_prefix_at_path_tokens() {
    let maps = vec![CcPrefixMap {
        from: "/work".to_string(),
        to: crate::path_normalizer::configured_base_dir_target(0),
    }];
    let input = b"/work/src /workspace/src /opt/work/src -I/work/include".to_vec();
    assert_eq!(
        String::from_utf8(apply_cc_prefix_maps_to_bytes(input, &maps)).unwrap(),
        "/kache/base-dir-0/src /kache/base-dir-0space/src /opt/work/src -I/kache/base-dir-0/include"
    );
}

#[test]
fn cc_configured_windows_root_has_portable_variants() {
    let parsed =
        CcArgs::parse(&s(&["cc", "-c", "C:/Build/Root/src/foo.c", "-o", "foo.o"])).unwrap();
    let maps = cc_prefix_maps_cfg(
        &parsed,
        Path::new("C:/Build/Root"),
        None,
        None,
        &["C:/Build/Root".to_string()],
    );
    let target = crate::path_normalizer::configured_base_dir_target(0);
    for variant in [
        "C:/Build/Root",
        r"C:\Build\Root",
        "c:/Build/Root",
        r"c:\Build\Root",
    ] {
        assert!(
            maps.iter()
                .any(|map| map.from == variant && map.to == target),
            "missing configured Windows variant {variant:?}: {maps:?}"
        );
    }
}

#[test]
fn cc_configured_posix_root_does_not_match_windows_drive_path() {
    let maps = crate::path_normalizer::configured_base_dir_prefix_maps(&["/snap".to_string()])
        .into_iter()
        .map(|(from, to)| CcPrefixMap { from, to })
        .collect::<Vec<_>>();
    assert!(maps.iter().all(|map| map.from != r"\snap"));
    assert_eq!(
        apply_cc_prefix_maps_to_bytes(b"C:/snap/pkg /snap/pkg".to_vec(), &maps),
        b"C:/snap/pkg /kache/base-dir-0/pkg"
    );
}

/// an out-of-tree (sibling) build must produce
/// the SAME prefix-map sentinel set regardless of where the tree lives, so
/// the cc cache key converges across machines / a relocate. Previously a
/// deep common root got `<CC_ROOT>` while a shallow / temp one did not,
/// flipping the set (which is hashed into the key) and forcing a miss.
#[test]
fn cc_prefix_maps_sentinel_set_is_location_independent_for_out_of_tree() {
    let sentinels = |cwd: &str, src: &str| -> Vec<String> {
        let parsed = CcArgs::parse(&s(&["cc", "-c", src, "-o", "foo.o"])).unwrap();
        let mut set: Vec<String> = cc_prefix_maps_cfg(&parsed, Path::new(cwd), None, None, &[])
            .iter()
            .map(|m| m.to.clone())
            .collect();
        set.sort_unstable();
        set.dedup();
        set
    };
    // Same sibling out-of-tree topology (build dir is a sibling of the
    // source dir), at a deep root vs a shallow / temp-like root.
    let deep = sentinels("/home/user/proj/build", "/home/user/proj/src/foo.c");
    let shallow = sentinels("/tmp/build", "/tmp/src/foo.c");
    assert_eq!(
        deep, shallow,
        "out-of-tree prefix-map sentinel set must not depend on absolute location"
    );
    assert!(
        deep.iter().any(|value| value == CC_ROOT_SENTINEL)
            && deep.iter().any(|value| value == CC_BUILD_SENTINEL),
        "out-of-tree build should fold the build and shared-root sentinels, got {deep:?}"
    );
    // When a usable shared root exists, `<CC_ROOT>` (which preserves the
    // relative path) replaces the flattening `<CC_SOURCE>` — see
    // `cc_prefix_maps_preserve_source_parent_dir_for_out_of_tree`.
    assert!(
        !deep.iter().any(|value| value == CC_SOURCE_SENTINEL),
        "a usable shared root makes <CC_SOURCE> redundant, got {deep:?}"
    );

    // A bare filesystem root as the only common ancestor must NOT be folded
    // — mapping `/` would collapse unrelated absolute paths. With no usable
    // shared root, `<CC_SOURCE>` is the fallback that normalizes the source.
    let rooted = sentinels("/build", "/src/foo.c");
    assert!(
        !rooted.iter().any(|value| value == CC_ROOT_SENTINEL)
            && rooted.iter().any(|value| value == CC_SOURCE_SENTINEL),
        "a bare root must fall back to <CC_SOURCE>, not <CC_ROOT>, got {rooted:?}"
    );
}

/// an out-of-tree build's source `__FILE__` must keep
/// its directory structure under the shared-root sentinel, NOT collapse to a
/// flat `<CC_SOURCE>/<file>`. Chromium's `base/location.cc` has a
/// compile-time `static_assert(StrEndsWith(__FILE__, …, "base/location.cc"))`;
/// flattening the parent dir breaks it and the cold Firefox bench fails to
/// compile. Regression guard for that fix.
#[test]
fn cc_prefix_maps_preserve_source_parent_dir_for_out_of_tree() {
    let src = "/home/user/proj/src/security/sandbox/chromium/base/location.cc";
    let parsed = CcArgs::parse(&s(&["cc", "-c", src, "-o", "location.o"])).unwrap();
    // Sibling out-of-tree build dir (objdir is not under the source dir).
    let maps = cc_prefix_maps_for(&parsed, Path::new("/home/user/proj/obj/security"));

    // `__FILE__` as the compiler emits it is the source path put through the
    // same prefix maps the cache key uses.
    let got = String::from_utf8(apply_cc_prefix_maps_to_bytes(
        src.as_bytes().to_vec(),
        &maps,
    ))
    .unwrap();

    assert!(
        got.ends_with("base/location.cc"),
        "source __FILE__ must keep the base/ parent dir, got {got:?} from {maps:?}"
    );
    assert!(
        !got.contains(CC_SOURCE_SENTINEL),
        "source path must not collapse to a flat <CC_SOURCE>, got {got:?}"
    );
}

/// Issue #78: an explicit `-isysroot <sdk>` is mapped to `<SDKROOT>` so
/// the SDK path that rides in the resolved `cc -###` tokens stops
/// keying the artifact per-install.
#[test]
fn cc_prefix_maps_cfg_maps_explicit_isysroot_to_sdkroot_sentinel() {
    let sdk = "/Applications/Xcode_15.2.app/Contents/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX14.2.sdk";
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-isysroot",
        sdk,
        "-c",
        "/work/checkout/src/foo.c",
        "-o",
        "foo.o",
    ]))
    .unwrap();
    let maps = cc_prefix_maps_cfg(&parsed, Path::new("/work/checkout"), None, None, &[]);
    assert!(
        maps.iter()
            .any(|m| m.from == sdk && m.to == CC_SDKROOT_SENTINEL),
        "explicit -isysroot must map to <SDKROOT>, got {maps:?}"
    );
}

/// Issue #78: when there's no `-isysroot`, the `SDKROOT` env value
/// (threaded in by [`cc_prefix_maps`]) provides the SDK path to strip.
#[test]
fn cc_prefix_maps_cfg_maps_sdkroot_env_to_sentinel() {
    let sdk = "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk";
    let parsed =
        CcArgs::parse(&s(&["cc", "-c", "/work/checkout/src/foo.c", "-o", "foo.o"])).unwrap();
    let maps = cc_prefix_maps_cfg(
        &parsed,
        Path::new("/work/checkout"),
        None,
        Some(Path::new(sdk)),
        &[],
    );
    assert!(
        maps.iter()
            .any(|m| m.from == sdk && m.to == CC_SDKROOT_SENTINEL),
        "SDKROOT env must map to <SDKROOT>, got {maps:?}"
    );
}

/// An explicit `-isysroot` wins over the `SDKROOT` env value (mirrors
/// clang's own precedence), so only the on-command-line SDK is mapped.
#[test]
fn cc_prefix_maps_cfg_isysroot_wins_over_sdkroot_env() {
    let arg_sdk = "/Applications/Xcode_15.2.app/Contents/Developer/.../MacOSX14.2.sdk";
    let env_sdk = "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk";
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-isysroot",
        arg_sdk,
        "-c",
        "/work/checkout/src/foo.c",
        "-o",
        "foo.o",
    ]))
    .unwrap();
    let maps = cc_prefix_maps_cfg(
        &parsed,
        Path::new("/work/checkout"),
        None,
        Some(Path::new(env_sdk)),
        &[],
    );
    assert!(
        maps.iter().any(|m| m.from == arg_sdk),
        "explicit -isysroot must be the SDK that is mapped, got {maps:?}"
    );
    assert!(
        !maps.iter().any(|m| m.from == env_sdk),
        "SDKROOT env must be ignored when -isysroot is explicit, got {maps:?}"
    );
}

/// No `-isysroot` and no `SDKROOT` → no `<SDKROOT>` map (the bare
/// `cc -c` / non-Apple case is left untouched; issue #78 follow-up).
#[test]
fn cc_prefix_maps_cfg_no_sdk_adds_no_sdkroot_map() {
    let parsed =
        CcArgs::parse(&s(&["cc", "-c", "/work/checkout/src/foo.c", "-o", "foo.o"])).unwrap();
    let maps = cc_prefix_maps_cfg(&parsed, Path::new("/work/checkout"), None, None, &[]);
    assert!(
        !maps.iter().any(|m| m.to == CC_SDKROOT_SENTINEL),
        "no SDK source means no <SDKROOT> map, got {maps:?}"
    );
}

/// The headline portability property: the same TU compiled against the
/// same SDK *contents* at two different install paths normalizes to the
/// same key bytes. Drives a resolved-`-###`-shaped token (carrying the
/// SDK path) through the maps each build would compute and asserts the
/// results are byte-identical — i.e. the two builds would share a hit.
#[test]
fn sdkroot_map_normalizes_resolved_tokens_identically_across_installs() {
    let sdk_a = "/Applications/Xcode_15.2.app/Contents/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX14.2.sdk";
    let sdk_b = "/Library/Developer/CommandLineTools/SDKs/MacOSX14.2.sdk";
    let cwd = Path::new("/work/checkout");

    let parsed_a = CcArgs::parse(&s(&[
        "cc",
        "-isysroot",
        sdk_a,
        "-c",
        "/work/checkout/src/foo.c",
        "-o",
        "foo.o",
    ]))
    .unwrap();
    let parsed_b = CcArgs::parse(&s(&[
        "cc",
        "-isysroot",
        sdk_b,
        "-c",
        "/work/checkout/src/foo.c",
        "-o",
        "foo.o",
    ]))
    .unwrap();

    let maps_a = cc_prefix_maps_cfg(&parsed_a, cwd, None, None, &[]);
    let maps_b = cc_prefix_maps_cfg(&parsed_b, cwd, None, None, &[]);

    // A resolved `-cc1` token as `cc -###` would emit it, per install.
    let token_a = format!("-internal-isystem{sdk_a}/usr/include").into_bytes();
    let token_b = format!("-internal-isystem{sdk_b}/usr/include").into_bytes();

    let norm_a = apply_cc_prefix_maps_to_bytes(token_a, &maps_a);
    let norm_b = apply_cc_prefix_maps_to_bytes(token_b, &maps_b);

    assert_eq!(
        norm_a, norm_b,
        "same SDK contents at different install paths must normalize to the same key bytes"
    );
    assert_eq!(
        String::from_utf8_lossy(&norm_a),
        format!("-internal-isystem{CC_SDKROOT_SENTINEL}/usr/include")
    );
}

/// The kill-switch: any explicit off-value disables cc path
/// normalization; everything else (including unset and empty) leaves it
/// on — normalization is the default, opt-out only.
#[test]
fn parse_cc_normalize_toggle_defaults_on_opts_out_explicitly() {
    for on in [
        None,
        Some("1"),
        Some("yes"),
        Some("on"),
        Some(""),
        Some("garbage"),
    ] {
        assert!(parse_cc_normalize_toggle(on), "{on:?} should keep it on");
    }
    for off in [
        Some("0"),
        Some("false"),
        Some("off"),
        Some("no"),
        Some("  OFF "),
    ] {
        assert!(!parse_cc_normalize_toggle(off), "{off:?} should disable it");
    }
}

#[cfg(unix)]
#[test]
fn execute_propagates_non_zero_exit_when_compiler_runs_and_fails() {
    let compiler = CcCompiler::new();
    let parsed = compiler.parse(&["false".to_string()]).unwrap();
    let result = compiler
        .execute(&parsed)
        .expect("a failed-but-spawned compiler is Ok(non-zero), not Err");
    assert_ne!(
        result.exit_code, 0,
        "non-zero exit must reach the caller via CompileResult.exit_code"
    );
}

/// `execute` with a brief retry on ETXTBSY:
/// tests that write a stand-in compiler script and spawn it immediately
/// race any concurrent test's fork, which can still hold the script's
/// write fd open at exec time. The window is microseconds, so a handful
/// of retries clears it; an error that persists past them is real.
#[cfg(unix)]
fn execute_retrying_etxtbsy(compiler: &CcCompiler, parsed: &CcArgs) -> Result<CompileResult> {
    let mut last = compiler.execute(parsed);
    for _ in 0..10 {
        let is_etxtbsy = last.as_ref().err().is_some_and(|e| {
            e.root_cause()
                .downcast_ref::<std::io::Error>()
                // 26 == ETXTBSY on both Linux and macOS.
                .is_some_and(|io| io.raw_os_error() == Some(26))
        });
        if !is_etxtbsy {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        last = compiler.execute(parsed);
    }
    last
}

#[cfg(unix)]
/// `-E` to a named file and `-E` to stdout are both cacheable.
/// `-o -` is still refused.
#[test]
fn preprocess_to_a_file_and_to_stdout_are_cacheable() {
    let to_file = CcArgs::parse(&s(&["cc", "-E", "unit.c", "-o", "unit.i"])).unwrap();
    assert_eq!(to_file.mode, CompileMode::Preprocess);
    assert!(
        to_file.refuse_reasons(&[]).is_empty(),
        "a named output is the artifact: {:?}",
        to_file.refuse_reasons(&[])
    );
    assert_eq!(
        to_file.object_output_path(),
        Some(PathBuf::from("unit.i")),
        "the named output is what restore has to write"
    );

    let to_stdout = CcArgs::parse(&s(&["cc", "-E", "unit.c"])).unwrap();
    assert_eq!(to_stdout.mode, CompileMode::Preprocess);
    assert!(to_stdout.output.is_none(), "-E without -o writes stdout");
    assert!(
        to_stdout.refuse_reasons(&[]).is_empty(),
        "-E to stdout must cache: {:?}",
        to_stdout.refuse_reasons(&[])
    );

    let dash_o = CcArgs::parse(&s(&["cc", "-E", "unit.c", "-o", "-"])).unwrap();
    let reasons = dash_o.refuse_reasons(&[]);
    assert!(
        reasons.iter().any(|reason| matches!(
            reason,
            RefuseReason::Unsupported(message) if message.contains("to stdout")
        )),
        "-o - is still refused: {reasons:?}"
    );
}

#[cfg(unix)]
#[test]
fn execute_stages_preprocess_stdout_as_an_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("unit.c");
    std::fs::write(&source, "int kache_stdout_marker;\n").unwrap();
    let compiler = CcCompiler::new();
    let parsed = compiler
        .parse(&s(&["cc", "-E", source.to_str().unwrap()]))
        .unwrap();
    assert!(parsed.output.is_none());
    let result = execute_retrying_etxtbsy(&compiler, &parsed).expect("cc -E should run");
    assert_eq!(result.exit_code, 0, "stderr={}", result.stderr);
    assert_eq!(result.artifacts.outputs().len(), 1);
    assert_eq!(
        result.artifacts.outputs()[0].store_name,
        CC_STDOUT_STORE_NAME
    );
    let staged = std::fs::read(&result.artifacts.outputs()[0].path).unwrap();
    assert!(
        staged
            .windows(b"kache_stdout_marker".len())
            .any(|w| w == b"kache_stdout_marker"),
        "staged stdout must hold the expansion, got {}",
        String::from_utf8_lossy(&staged)
    );
    assert!(
        result.stdout.contains("kache_stdout_marker"),
        "miss path still prints the expansion on stdout"
    );
    assert!(
        !result.keepalive.is_empty(),
        "the staging file must outlive execute"
    );
}

#[test]
fn cc_expansion_is_stdout_only_without_dash_o() {
    let stdout = CcArgs::parse(&s(&["cc", "-E", "unit.c"])).unwrap();
    let named = CcArgs::parse(&s(&["cc", "-E", "unit.c", "-o", "unit.i"])).unwrap();
    let compile = CcArgs::parse(&s(&["cc", "-c", "unit.c", "-o", "unit.o"])).unwrap();
    assert!(cc_expansion_is_stdout(&stdout));
    assert!(!cc_expansion_is_stdout(&named));
    assert!(!cc_expansion_is_stdout(&compile));
}

#[test]
fn cc_is_internal_key_probe_reads_the_probe_env() {
    let _lock = crate::test_support::process_state_test_lock();
    let previous = std::env::var_os("KACHE_CC_KEY_PROBE");
    unsafe {
        std::env::remove_var("KACHE_CC_KEY_PROBE");
    }
    assert!(!cc_is_internal_key_probe());
    unsafe {
        std::env::set_var("KACHE_CC_KEY_PROBE", "1");
    }
    assert!(cc_is_internal_key_probe());
    unsafe {
        match previous {
            Some(value) => std::env::set_var("KACHE_CC_KEY_PROBE", value),
            None => std::env::remove_var("KACHE_CC_KEY_PROBE"),
        }
    }
}

#[cfg(unix)]
#[test]
fn failed_stdout_preprocess_does_not_stage_an_artifact() {
    let compiler = CcCompiler::new();
    let parsed = compiler
        .parse(&s(&["cc", "-E", "/no/such/kache-missing.c"]))
        .unwrap();
    let result = execute_retrying_etxtbsy(&compiler, &parsed).expect("cc -E should spawn");
    assert_ne!(result.exit_code, 0);
    assert!(
        result.artifacts.is_empty(),
        "a failed -E must not cache stdout, got {:?}",
        result
            .artifacts
            .outputs()
            .iter()
            .map(|a| &a.store_name)
            .collect::<Vec<_>>()
    );
}

#[cfg(unix)]
#[test]
fn execute_named_preprocess_does_not_stage_stdout_blob() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("unit.c");
    let out = dir.path().join("unit.i");
    std::fs::write(&source, "int named;\n").unwrap();
    let compiler = CcCompiler::new();
    let parsed = compiler
        .parse(&s(&[
            "cc",
            "-E",
            source.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ]))
        .unwrap();
    let result = execute_retrying_etxtbsy(&compiler, &parsed).expect("cc -E -o should run");
    assert_eq!(result.exit_code, 0, "stderr={}", result.stderr);
    assert!(
        result
            .artifacts
            .outputs()
            .iter()
            .all(|a| a.store_name != CC_STDOUT_STORE_NAME),
        "named -E must not replace the -o file with a stdout blob, got {:?}",
        result
            .artifacts
            .outputs()
            .iter()
            .map(|a| &a.store_name)
            .collect::<Vec<_>>()
    );
}

#[cfg(unix)]
#[test]
fn successful_non_compile_execute_never_discovers_cache_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("linker.sh");
    let source = dir.path().join("foo.c");
    let output = dir.path().join("foo.o");
    std::fs::write(&source, "int main(void) { return 0; }\n").unwrap();
    kache_fs::testutil::write_executable(&script, "#!/bin/sh\nprintf object > \"$3\"\n");

    let compiler = CcCompiler::new();
    let parsed = compiler
        .parse(&[
            script.to_string_lossy().into_owned(),
            source.to_string_lossy().into_owned(),
            "-o".to_string(),
            output.to_string_lossy().into_owned(),
        ])
        .unwrap();
    assert_eq!(parsed.mode, CompileMode::Link);

    let result = execute_retrying_etxtbsy(&compiler, &parsed).expect("stand-in linker should run");
    assert_eq!(result.exit_code, 0);
    assert!(output.exists(), "stand-in linker should create its output");
    assert!(
        result.artifacts.is_empty(),
        "a successful link must remain passthrough-only even when its output resembles an object"
    );
}

#[cfg(unix)]
#[test]
fn failed_compile_execute_never_discovers_leftover_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("compiler.sh");
    let source = dir.path().join("foo.c");
    let object = dir.path().join("foo.o");
    std::fs::write(&source, "int answer(void) { return 42; }\n").unwrap();
    kache_fs::testutil::write_executable(&script, "#!/bin/sh\nprintf object > \"$4\"\nexit 1\n");

    let compiler = CcCompiler::new();
    let parsed = compiler
        .parse(&[
            script.to_string_lossy().into_owned(),
            source.to_string_lossy().into_owned(),
            "-c".to_string(),
            "-o".to_string(),
            object.to_string_lossy().into_owned(),
        ])
        .unwrap();
    assert_eq!(parsed.mode, CompileMode::Compile);

    let result = execute_retrying_etxtbsy(&compiler, &parsed)
        .expect("failed-but-spawned compiler should return a result");
    assert_ne!(result.exit_code, 0);
    assert!(
        object.exists(),
        "stand-in compiler should leave an object behind before failing"
    );
    assert!(
        result.artifacts.is_empty(),
        "failed compiles must never publish artifacts even when the compiler left outputs"
    );
}

#[test]
fn classify_output_delegates_to_shared_classifier() {
    let compiler = CcCompiler::new();
    let parsed = compiler.parse(&s(&["cc"])).unwrap();
    assert_eq!(
        compiler.classify_output(&parsed, "foo.o"),
        ArtifactKind::Object
    );
    assert_eq!(
        compiler.classify_output(&parsed, "libfoo.dylib"),
        ArtifactKind::DynamicLibrary
    );
    assert_eq!(
        compiler.classify_output(&parsed, "foo.d"),
        ArtifactKind::DepInfo
    );
    assert_eq!(
        compiler.classify_output(&parsed, "foo.o.pp"),
        ArtifactKind::DepInfo
    );
}

#[test]
fn output_discovery_keeps_arbitrary_mf_paths_semantically_depinfo() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("foo.c");
    let object = dir.path().join("foo.o");
    std::fs::write(&source, "int answer(void) { return 42; }\n").unwrap();
    std::fs::write(&object, b"object").unwrap();

    for dep_name in ["foo.d.tmp", "extensionless", "foo.unrelated"] {
        let depinfo = dir.path().join(dep_name);
        std::fs::write(&depinfo, b"foo.o: foo.c\n").unwrap();
        let parsed = CcCompiler::new()
            .parse(&[
                "cc".to_string(),
                "-c".to_string(),
                source.to_string_lossy().into_owned(),
                "-o".to_string(),
                object.to_string_lossy().into_owned(),
                "-MMD".to_string(),
                "-MF".to_string(),
                depinfo.to_string_lossy().into_owned(),
            ])
            .unwrap();

        let artifacts = discover_cc_output_artifacts(&parsed);
        assert_eq!(artifacts.outputs().len(), 2);
        assert_eq!(artifacts.outputs()[0].kind, ArtifactKind::Object);
        assert_eq!(artifacts.outputs()[1].path, depinfo);
        assert_eq!(artifacts.outputs()[1].kind, ArtifactKind::DepInfo);
        assert_eq!(artifacts.outputs()[1].store_name, CC_DEPINFO_STORE_NAME);
        assert_eq!(
            classify_by_filename(&artifacts.outputs()[1].store_name),
            ArtifactKind::DepInfo,
            "the semantic store name must survive metadata-only classification"
        );
    }
}

// ── existing output path semantics (#645) ─────────────────────

#[test]
fn compiler_output_paths_covers_every_multi_source_default_output() {
    let parsed = CcArgs::parse(&s(&["cc", "-c", "src/alpha.c", "other/beta.c", "-MMD"])).unwrap();

    assert_eq!(
        parsed.compiler_output_paths(),
        vec![
            PathBuf::from("alpha.o"),
            PathBuf::from("beta.o"),
            PathBuf::from("alpha.d"),
            PathBuf::from("beta.d"),
        ]
    );
}

#[test]
fn compiler_output_paths_ignores_object_shape_outside_compile_mode() {
    let parsed = CcArgs::parse(&s(&["cc", "-E", "foo.c", "-o", "foo.o"])).unwrap();

    assert!(parsed.compiler_output_paths().is_empty());
    assert!(!parsed.requires_compiler_output_semantics());
}

#[test]
fn cc_output_safety_allows_existing_writable_private_regular_file() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("plain.o");
    std::fs::write(&output, b"ordinary compiler output").unwrap();

    let output_str = output.to_string_lossy().into_owned();
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", &output_str])).unwrap();

    assert!(!parsed.requires_compiler_output_semantics());
    assert!(!parsed.refuse_reasons(&[]).iter().any(|reason| {
        reason
            .description()
            .contains("requires compiler write semantics")
    }));
    assert_eq!(
        discover_cc_output_artifacts(&parsed).outputs().len(),
        1,
        "post-compile discovery may ingest an independent regular file"
    );
}

#[test]
fn regular_output_writability_distinguishes_readonly_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("permissions.o");
    std::fs::write(&output, b"ordinary compiler output").unwrap();

    let writable = std::fs::metadata(&output).unwrap();
    let original_permissions = writable.permissions();
    assert!(regular_output_is_owner_writable(&writable));

    let mut readonly_permissions = original_permissions.clone();
    readonly_permissions.set_readonly(true);
    std::fs::set_permissions(&output, readonly_permissions).unwrap();
    let readonly = std::fs::metadata(&output).unwrap();
    assert!(!regular_output_is_owner_writable(&readonly));

    // Windows refuses to remove a read-only file, so restore the exact
    // original permissions before the temporary directory is dropped.
    std::fs::set_permissions(&output, original_permissions).unwrap();
}

/// A user-owned read-only output must reach the selected compiler intact.
#[cfg(unix)]
#[test]
fn cc_output_safety_refuses_readonly_regular_file() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("readonly.o");
    std::fs::write(&output, b"user-owned").unwrap();
    std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o444)).unwrap();
    let before = std::fs::metadata(&output).unwrap();

    let output_str = output.to_string_lossy().into_owned();
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", &output_str])).unwrap();

    assert!(parsed.requires_compiler_output_semantics());
    assert!(parsed.refuse_reasons(&[]).iter().any(|reason| {
        reason
            .description()
            .contains("requires compiler write semantics")
    }));
    assert_eq!(discover_cc_output_artifacts(&parsed).outputs().len(), 1);
    let after = std::fs::metadata(&output).unwrap();
    assert_eq!((after.dev(), after.ino()), (before.dev(), before.ino()));
    assert_eq!(std::fs::read(&output).unwrap(), b"user-owned");
}

#[cfg(unix)]
#[test]
fn cc_output_safety_refuses_regular_file_without_owner_write() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("group-writable.o");
    std::fs::write(&output, b"user-owned").unwrap();
    std::fs::set_permissions(&output, std::fs::Permissions::from_mode(0o460)).unwrap();

    let output_str = output.to_string_lossy().into_owned();
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", &output_str])).unwrap();

    assert!(parsed.requires_compiler_output_semantics());
    assert_eq!(discover_cc_output_artifacts(&parsed).outputs().len(), 1);
    assert_eq!(std::fs::read(&output).unwrap(), b"user-owned");
}

#[cfg(unix)]
#[test]
fn cc_output_safety_checks_explicit_depinfo_path() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let object = dir.path().join("foo.o");
    let depinfo = dir.path().join("custom.tmp");
    std::fs::write(&depinfo, b"user-owned depinfo").unwrap();
    std::fs::set_permissions(&depinfo, std::fs::Permissions::from_mode(0o444)).unwrap();

    let object_str = object.to_string_lossy().into_owned();
    let depinfo_str = depinfo.to_string_lossy().into_owned();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        "foo.c",
        "-MMD",
        "-MF",
        &depinfo_str,
        "-o",
        &object_str,
    ]))
    .unwrap();

    assert!(parsed.requires_compiler_output_semantics());
    assert!(parsed.refuse_reasons(&[]).iter().any(|reason| {
        reason
            .description()
            .contains("requires compiler write semantics")
    }));
    assert_eq!(std::fs::read(&depinfo).unwrap(), b"user-owned depinfo");
}

/// A compiler may write through or replace a symlink. Cache restore must
/// not choose those semantics on the selected compiler's behalf.
#[cfg(unix)]
#[test]
fn cc_output_safety_refuses_symlinked_object() {
    use std::fs;
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("real.o");
    let output = dir.path().join("link.o");
    fs::write(&target, b"original").unwrap();
    symlink(&target, &output).unwrap();

    let output_str = output.to_string_lossy().into_owned();
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", &output_str])).unwrap();

    assert!(
        parsed.requires_compiler_output_semantics(),
        "an existing output symlink must route through the real compiler"
    );
    assert!(
        fs::symlink_metadata(&output)
            .unwrap()
            .file_type()
            .is_symlink(),
        "classification must leave the -o symlink in place"
    );
    assert_eq!(fs::read(&target).unwrap(), b"original");
}

/// Both writable and read-only hardlinks require compiler-native behavior.
#[cfg(unix)]
#[test]
fn cc_output_safety_refuses_all_hardlinks() {
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("real.o");
    let output = dir.path().join("link.o");
    fs::write(&target, b"original").unwrap();
    fs::hard_link(&target, &output).unwrap();

    let output_str = output.to_string_lossy().into_owned();
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", &output_str])).unwrap();

    assert!(parsed.requires_compiler_output_semantics());
    assert!(parsed.refuse_reasons(&[]).iter().any(|reason| {
        reason
            .description()
            .contains("requires compiler write semantics")
    }));

    let target_meta = fs::metadata(&target).unwrap();
    let output_meta = fs::metadata(&output).unwrap();
    assert_eq!(target_meta.dev(), output_meta.dev());
    assert_eq!(target_meta.ino(), output_meta.ino());
    assert_eq!(target_meta.nlink(), 2);
    assert!(
        discover_cc_output_artifacts(&parsed).is_empty(),
        "writable hardlinked outputs must not enter the blob store"
    );

    fs::set_permissions(&output, fs::Permissions::from_mode(0o444)).unwrap();
    assert!(
        parsed.requires_compiler_output_semantics(),
        "read-only hardlinks are user-owned unless proven otherwise"
    );
    assert!(discover_cc_output_artifacts(&parsed).is_empty());
}

/// A user-owned non-regular output must never be unlinked by pre-clean or
/// admitted to blob ingestion. A Unix socket gives the test a disposable
/// special file without risking a real device node.
#[cfg(unix)]
#[test]
fn cc_output_safety_preserves_and_refuses_non_regular_file() {
    use std::fs;
    use std::os::unix::fs::FileTypeExt;
    use std::os::unix::net::UnixListener;

    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("compiler-output.sock");
    let _listener = UnixListener::bind(&output).unwrap();

    let output_str = output.to_string_lossy().into_owned();
    let parsed = CcArgs::parse(&s(&["cc", "-c", "foo.c", "-o", &output_str])).unwrap();

    assert!(parsed.requires_compiler_output_semantics());
    assert!(parsed.refuse_reasons(&[]).iter().any(|reason| {
        reason
            .description()
            .contains("requires compiler write semantics")
    }));

    assert!(
        fs::symlink_metadata(&output)
            .unwrap()
            .file_type()
            .is_socket(),
        "classification must not unlink a non-regular compiler output"
    );
    assert!(
        discover_cc_output_artifacts(&parsed).is_empty(),
        "non-regular compiler outputs must not enter the blob store"
    );
}

#[test]
fn resolve_source_date_epoch_defaults_to_zero() {
    // No build value, no opt-out → kache's default pin makes the key
    // time-independent (warm rebuilds hit).
    assert_eq!(
        resolve_source_date_epoch(None, false).as_deref(),
        Some(std::ffi::OsStr::new("0"))
    );
}

#[test]
fn resolve_source_date_epoch_honors_build_value_verbatim() {
    use std::ffi::OsString;
    // A build that exports SOURCE_DATE_EPOCH is honored VERBATIM (untrimmed),
    // even with the opt-out set, so kache never normalizes a value the
    // compiler would reject into an accepted one (#423). Trimming
    // " 1700000000 " to "1700000000" would turn a build clang rejects into a
    // cached success — that masking is exactly what we must not do.
    assert_eq!(
        resolve_source_date_epoch(Some(OsString::from("1700000000")), false),
        Some(OsString::from("1700000000"))
    );
    assert_eq!(
        resolve_source_date_epoch(Some(OsString::from(" 1700000000 ")), true),
        Some(OsString::from(" 1700000000 ")),
        "a build value is passed through untrimmed and wins over passthrough"
    );
    // An empty build value is honored as set (the compiler gets ""), not
    // silently replaced with "0".
    assert_eq!(
        resolve_source_date_epoch(Some(OsString::from("")), false),
        Some(OsString::from(""))
    );
}

#[test]
fn source_date_epoch_policy_uses_the_clients_environment() {
    let root = tempfile::tempdir().unwrap();
    let default = InvocationEnv::from_parts(
        [] as [(&str, &str); 0],
        Some(root.path().to_owned()),
        None,
        root.path().to_owned(),
    );
    assert_eq!(
        effective_source_date_epoch_for(&default).as_deref(),
        Some(OsStr::new("0"))
    );
    for policy in ["passthrough", "wallclock", "off", " PASSTHROUGH "] {
        let mut client = default.clone();
        client.set("KACHE_CC_SOURCE_DATE_EPOCH", policy);
        assert_eq!(effective_source_date_epoch_for(&client), None, "{policy}");
        client.set("SOURCE_DATE_EPOCH", " 1700000000 ");
        assert_eq!(
            effective_source_date_epoch_for(&client).as_deref(),
            Some(OsStr::new(" 1700000000 ")),
            "the build value takes precedence and remains untrimmed"
        );
    }
    assert_eq!(
        effective_source_date_epoch_for(&default).as_deref(),
        Some(OsStr::new("0"))
    );
}

#[cfg(unix)]
#[test]
fn execute_pins_source_date_epoch_on_real_compile() {
    // The real compile must export kache's effective SOURCE_DATE_EPOCH so a
    // __DATE__/__TIME__ TU bakes the same date the time-stable key was
    // probed with (no stale-timestamp false hit — #423). Stand-in compiler:
    // a shell that records the SOURCE_DATE_EPOCH it sees into the object.
    use std::fs;

    let dir = tempfile::tempdir().unwrap();
    let obj = dir.path().join("stamp.o");
    let src = dir.path().join("stamp.c");
    fs::write(&src, b"int x;\n").unwrap();
    let obj_str = obj.to_string_lossy().into_owned();
    let src_str = src.to_string_lossy().into_owned();

    // `printf` writes whatever SOURCE_DATE_EPOCH the child process received.
    let script = format!("printf %s \"${{SOURCE_DATE_EPOCH-UNSET}}\" > '{obj_str}'");
    let compiler = CcCompiler::new();
    let parsed = compiler
        .parse(&[
            "sh".to_string(),
            "-c".to_string(),
            script,
            src_str,
            "-c".to_string(),
            "-o".to_string(),
            obj_str.clone(),
        ])
        .unwrap();

    let result = compiler.execute(&parsed).expect("execute must not Err");
    assert_eq!(result.exit_code, 0);
    let baked = fs::read_to_string(&obj).unwrap();
    // Robust against an ambient SOURCE_DATE_EPOCH in the test env: the child
    // must see exactly what the resolver computes (and never "UNSET").
    let expected = effective_source_date_epoch_for(&parsed.invocation_env)
        .map(|v| v.to_string_lossy().into_owned())
        .unwrap_or_default();
    assert_eq!(
        baked, expected,
        "real compile must inherit kache's pinned SOURCE_DATE_EPOCH"
    );
    assert_ne!(
        baked, "UNSET",
        "SOURCE_DATE_EPOCH must be set on the compile"
    );
}

// ── Layer 4: Firefox-corpus clang-cl flag classification ─────

#[test]
fn clang_cl_layer4_flag_classification() {
    use crate::compiler::flags::{Dialect, FlagClass};
    let cl = Dialect::Cl;
    // object-material → CapturedByProbe
    for f in [
        "-EHsc",
        "-EHs-c-",
        "/EHsc",
        "-GR-",
        "/GR-",
        "-GS-",
        "/GS",
        "-Brepro",
        "-utf-8",
        "-Zc:wchar_t",
        "-Zc:forScope-",
    ] {
        assert_eq!(
            classify_cc_flag(f, cl),
            Some(FlagClass::CapturedByProbe),
            "{f}"
        );
    }
    // -Zc:inline stays NoObjectEffect (Layer 2 Exact row matched first)
    assert_eq!(
        classify_cc_flag("-Zc:inline", cl),
        Some(FlagClass::NoObjectEffect)
    );
    // __FILE__-affecting → PreprocessorCaptured
    assert_eq!(
        classify_cc_flag("-FC", cl),
        Some(FlagClass::PreprocessorCaptured)
    );
    // no object effect → NoObjectEffect
    for f in [
        "-nologo",
        "-wd4800",
        "/wd4244",
        "-FS",
        "-Gm-",
        "-external:W0",
    ] {
        assert_eq!(
            classify_cc_flag(f, cl),
            Some(FlagClass::NoObjectEffect),
            "{f}"
        );
    }
    // refused (out of scope) → None
    assert_eq!(classify_cc_flag("-bigobj", cl), None);
    assert_eq!(classify_cc_flag("-showIncludes", cl), None);
}

#[test]
fn clang_cl_full_firefox_invocation_is_cacheable() {
    // Layer 2 + Layer 4 modeled flags (minus -Z7/-bigobj/-showIncludes).
    let p = CcArgs::parse(&s(&[
        "clang-cl",
        "-c",
        "foo.c",
        "-Fofoo.obj",
        "-std:c++20",
        "-fms-compatibility-version=19.50",
        "-guard:cf,nochecks",
        "-Gy",
        "-Gw",
        "-Oy",
        "-Zc:inline",
        "-Zc:wchar_t",
        "-MD",
        "-EHs-c-",
        "-GR-",
        "-GS-",
        "-nologo",
        "-wd4800",
        "-utf-8",
        "-FS",
        "-external:W0",
        "-Brepro",
        "-FC",
    ]))
    .unwrap();
    let refuse = p.refuse_reasons(&[]);
    assert!(
        refuse.is_empty(),
        "should cache, refused: {:?}",
        refuse.iter().map(|r| r.description()).collect::<Vec<_>>()
    );
    // -bigobj and -showIncludes still refuse.
    let big = CcArgs::parse(&s(&["clang-cl", "-c", "foo.c", "-Fofoo.obj", "-bigobj"])).unwrap();
    assert!(!big.refuse_reasons(&[]).is_empty());
}

#[test]
fn clang_cl_debug_flags_require_the_resolved_probe() {
    // /Z7 etc. are CapturedByProbe: their variant/codegen is only safely
    // keyed via `cc -###`, so the compile must require the probe (bail if
    // absent) — otherwise /ZI and /Z7, which differ, could collide.
    for f in ["/Z7", "/Zi", "/ZI", "/Zd", "-Z7"] {
        let p = CcArgs::parse(&s(&["clang-cl", "-c", "a.c", "-Foa.obj", f])).unwrap();
        assert!(
            cc_flags_need_resolved_invocation(&p),
            "{f}: clang-cl debug must require the -### probe (CapturedByProbe)"
        );
    }
    // A non-debug clang-cl compile with only modeled flags need NOT
    // require the probe (sanity: the assertion above isn't vacuously true).
    let nodebug = CcArgs::parse(&s(&["clang-cl", "-c", "a.c", "-Foa.obj"])).unwrap();
    assert!(
        !cc_flags_need_resolved_invocation(&nodebug),
        "plain clang-cl compile without debug flags must not require the probe"
    );
}

/// The per-TU path set handed to the probe must list every spelling a
/// cc1 line uses for a per-TU file: the path as written (`-o build/u00.o`)
/// AND the basename (`-main-file-name u00.c`). Missing the basename is
/// what left the key race half-fixed during development (#keyrace).
#[test]
fn cc_resolved_per_tu_paths_includes_full_path_and_basename() {
    let p = CcArgs::parse(&s(&["cc", "-c", "src/u00.c", "-o", "build/u00.o", "-O2"])).unwrap();
    let set: std::collections::HashSet<String> = cc_resolved_per_tu_paths(&p).into_iter().collect();
    assert!(set.contains("src/u00.c"), "full source path: {set:?}");
    assert!(set.contains("u00.c"), "source basename: {set:?}");
    assert!(set.contains("build/u00.o"), "full output path: {set:?}");
    assert!(set.contains("u00.o"), "output basename: {set:?}");
    assert!(!set.contains(""), "must never blank an empty token");
}

#[test]
fn cl_debug_path_inputs_folds_source_output_and_dir() {
    let comp = |args: &[&str]| cl_debug_path_inputs(&CcArgs::parse(&s(args)).unwrap());

    // Source filename leaks (H1): foo.c vs bar.c → different components.
    let foo = comp(&["clang-cl", "-c", "foo.c", "-Fofoo.obj", "/Z7"]);
    let bar = comp(&["clang-cl", "-c", "bar.c", "-Fobar.obj", "/Z7"]);
    assert!(foo.is_some() && bar.is_some());
    assert_ne!(
        foo, bar,
        "different source/output must change the component (H1/D3)"
    );

    // Absolute source path leaks (H2).
    let a1 = comp(&["clang-cl", "-c", "C:\\d1\\a.c", "-Foa.obj", "/Z7"]);
    let a2 = comp(&["clang-cl", "-c", "C:\\d2\\a.c", "-Foa.obj", "/Z7"]);
    assert_ne!(
        a1, a2,
        "absolute source path must change the component (H2)"
    );

    // Output name leaks independently (D3): same source, different -Fo.
    let p = comp(&["clang-cl", "-c", "a.c", "-Fopp.obj", "/Z7"]);
    let q = comp(&["clang-cl", "-c", "a.c", "-Foqq.obj", "/Z7"]);
    assert_ne!(p, q, "different -Fo must change the component (D3)");

    // Explicit -fdebug-compilation-dir is used (else current_dir()).
    let explicit = comp(&[
        "clang-cl",
        "-c",
        "a.c",
        "-Foa.obj",
        "/Z7",
        "-fdebug-compilation-dir=C:\\proj\\x",
    ])
    .unwrap();
    assert!(
        explicit.iter().any(|e| e.contains("C:\\proj\\x")),
        "explicit compilation-dir must appear in the component"
    );

    // /Zi, /ZI, -Zi also trigger the fold.
    for f in ["/Zi", "/ZI", "-Zi"] {
        assert!(
            comp(&["clang-cl", "-c", "a.c", "-Foa.obj", f]).is_some(),
            "{f} must fold"
        );
    }

    // Non-debug cl → None (no fold; preserves cross-CWD/name hit-rate).
    assert_eq!(comp(&["clang-cl", "-c", "a.c", "-Foa.obj"]), None);
    // gnu debug → None (gnu normalizes via -ffile-prefix-map, not this path).
    assert_eq!(comp(&["gcc", "-c", "a.c", "-g"]), None);
}

#[cfg(unix)]
fn include_dir_test_compiler(dir: &Path) -> (CcCompiler, PathBuf, PathBuf) {
    use std::fs;

    let fake_cc =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_cc_static.sh");
    let source = dir.join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    (CcCompiler::new(), fake_cc, source)
}

#[cfg(unix)]
fn include_dir_key_ctx(dir: &Path) -> (crate::cache_key::FileHasher<'static>, PathBuf) {
    (crate::cache_key::FileHasher::new(), dir.join("cache"))
}

/// The property the whole guard exists for, on the resolution path: a
/// header appearing in an earlier directory shadows one that was read,
/// without changing any recorded content, so the key has to move.
#[test]
fn include_shadowing_notices_a_header_appearing_ahead_of_the_one_read() {
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let read = second.join("header.h");
    fs::write(&read, "#define A 1\n").unwrap();
    let source = temp.path().join("unit.c");
    fs::write(&source, "#include \"header.h\"\nint x;\n").unwrap();

    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        first.to_str().unwrap(),
        "-I",
        second.to_str().unwrap(),
    ]))
    .unwrap();
    let inputs = vec![source.clone(), read.clone()];

    let before = digest_cc_include_shadowing(&parsed, &inputs).unwrap();
    fs::write(first.join("header.h"), "#define A 2\n").unwrap();
    let after = digest_cc_include_shadowing(&parsed, &inputs).unwrap();
    assert_ne!(
        before, after,
        "a header ahead of the one that was read must change the key"
    );

    // And removing it again returns to the original resolution.
    fs::remove_file(first.join("header.h")).unwrap();
    assert_eq!(
        digest_cc_include_shadowing(&parsed, &inputs).unwrap(),
        before
    );
}

/// The precision the walk did not have. A file that no unit could
/// include cannot shadow anything, so it must not move the key; the walk
/// invalidated every unit naming that directory.
#[test]
fn include_shadowing_ignores_a_name_that_was_never_read() {
    let temp = tempfile::tempdir().unwrap();
    let include = temp.path().join("inc");
    fs::create_dir(&include).unwrap();
    let read = include.join("header.h");
    fs::write(&read, "int h;\n").unwrap();
    let source = temp.path().join("unit.c");
    fs::write(&source, "#include \"header.h\"\nint x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        include.to_str().unwrap(),
    ]))
    .unwrap();
    let inputs = vec![source.clone(), read.clone()];

    let before = digest_cc_include_shadowing(&parsed, &inputs).unwrap();
    for name in ["unrelated.h", "other.hpp", "header.o", "notes.txt"] {
        fs::write(include.join(name), "x").unwrap();
    }
    assert_eq!(
        digest_cc_include_shadowing(&parsed, &inputs).unwrap(),
        before,
        "names no unit read cannot shadow and must not churn the key"
    );

    // The scale this buys: thousands of unrelated names cost nothing,
    // where the walk refused past its cap.
    let big = temp.path().join("big");
    fs::create_dir(&big).unwrap();
    for i in 0..12_000 {
        fs::write(big.join(format!("h{i}.h")), "x").unwrap();
    }
    let wide = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        include.to_str().unwrap(),
        "-I",
        big.to_str().unwrap(),
    ]))
    .unwrap();
    assert!(
        digest_cc_include_shadowing(&wide, &inputs).is_ok(),
        "a large include tree must resolve rather than refuse"
    );
    assert!(
        digest_cc_include_dir_names(&wide).is_err(),
        "the walk this replaces would have refused the same tree"
    );
}

/// A header read from outside any user directory can still be shadowed by
/// one, since user directories are searched first.
#[test]
fn include_shadowing_covers_headers_read_from_outside_the_user_dirs() {
    let temp = tempfile::tempdir().unwrap();
    let user = temp.path().join("user");
    let elsewhere = temp.path().join("elsewhere");
    fs::create_dir(&user).unwrap();
    fs::create_dir(&elsewhere).unwrap();
    let read = elsewhere.join("stdio.h");
    fs::write(&read, "int puts(const char*);\n").unwrap();
    let source = temp.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        user.to_str().unwrap(),
    ]))
    .unwrap();
    let inputs = vec![source.clone(), read.clone()];

    let before = digest_cc_include_shadowing(&parsed, &inputs).unwrap();
    fs::write(user.join("stdio.h"), "int puts(const char*);\n").unwrap();
    assert_ne!(
        digest_cc_include_shadowing(&parsed, &inputs).unwrap(),
        before,
        "a user dir gaining the name of a system header must change the key"
    );
}

/// A unit in `root` that includes `source_text`, parsed with `-I root/inc`.
fn probing_unit(root: &Path, source_text: &str) -> (CcArgs, PathBuf, PathBuf) {
    let include = root.join("inc");
    fs::create_dir_all(&include).unwrap();
    let source = root.join("unit.c");
    fs::write(&source, source_text).unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        include.to_str().unwrap(),
    ]))
    .unwrap();
    (parsed, source, include)
}

/// Whether `header` appearing in `include` changes the shadowing digest of
/// `inputs`. The header is removed again afterwards.
fn probed_header_moves_the_key(parsed: &CcArgs, inputs: &[PathBuf], header: &Path) -> bool {
    let before = digest_cc_include_shadowing(parsed, inputs).unwrap();
    fs::write(header, "#define VALUE 23\n").unwrap();
    let after = digest_cc_include_shadowing(parsed, inputs).unwrap();
    fs::remove_file(header).unwrap();
    before != after
}

/// The bug: a header that `__has_include` found absent was never read, so
/// its later appearance in a user directory left the key unchanged. Every
/// literal form of the probe must key the header it names.
#[test]
fn include_shadowing_keys_every_literal_probe_form() {
    for probe in [
        "__has_include(<optional.h>)",
        "__has_include(\"optional.h\")",
        "__has_include_next(<optional.h>)",
        "__has_include_next\t( \"optional.h\" )",
        "__has_include ( <optional.h> )",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (parsed, source, include) =
            probing_unit(temp.path(), &format!("#if {probe}\n#endif\nint x;\n"));
        assert!(
            probed_header_moves_the_key(&parsed, &[source], &include.join("optional.h")),
            "{probe}: the probed header appearing must change the key"
        );
    }
}

#[test]
fn an_absolute_header_probe_tracks_availability_without_search_directories() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("unit.c");
    let optional = temp.path().join("optional.h");
    fs::write(
        &source,
        format!(
            "#if __has_include(<{}>)\n#endif\nint x;\n",
            optional.display()
        ),
    )
    .unwrap();
    let parsed = CcArgs::parse(&s(&["cc", "-c", source.to_str().unwrap()])).unwrap();
    let before = digest_cc_include_shadowing(&parsed, std::slice::from_ref(&source)).unwrap();
    fs::write(&optional, "#define VALUE 23\n").unwrap();
    let after = digest_cc_include_shadowing(&parsed, std::slice::from_ref(&source)).unwrap();
    assert_ne!(
        before, after,
        "an absolute probe needs no include search root"
    );
    fs::remove_file(optional).unwrap();
    assert_eq!(
        before,
        digest_cc_include_shadowing(&parsed, &[source]).unwrap()
    );
}

/// The preprocessor joins a backslash-newline before it reads the probe, so
/// a probe split across lines still tests its header.
#[test]
fn include_shadowing_keys_a_probe_split_by_line_continuations() {
    let temp = tempfile::tempdir().unwrap();
    let (parsed, source, include) = probing_unit(
        temp.path(),
        "#if __has_inc\\\r\nlude(\\\n<optional.h>)\n#endif\nint x;\n",
    );
    assert!(probed_header_moves_the_key(
        &parsed,
        &[source],
        &include.join("optional.h")
    ));
}

/// A quoted probe in a header searches that header's own directory first,
/// and that directory need not be a user directory itself.
#[test]
fn include_shadowing_keys_a_quoted_probe_beside_its_header() {
    let temp = tempfile::tempdir().unwrap();
    let (parsed, source, include) = probing_unit(temp.path(), "#include \"sub/avail.h\"\nint x;\n");
    let sub = include.join("sub");
    fs::create_dir(&sub).unwrap();
    let header = sub.join("avail.h");
    fs::write(&header, "#if __has_include(\"optional.h\")\n#endif\n").unwrap();
    assert!(probed_header_moves_the_key(
        &parsed,
        &[source, header],
        &sub.join("optional.h")
    ));
}

/// Feature tests on the operator and a fallback definition of it, as the
/// macOS SDK's `sys/cdefs.h` carries, are no probes. A header with them
/// still keys the probe it makes, and is not refused.
#[test]
fn include_shadowing_keys_a_probe_beside_fallback_definitions() {
    let temp = tempfile::tempdir().unwrap();
    let (parsed, source, include) = probing_unit(
        temp.path(),
        "#ifndef __has_include\n\
         #  define __has_include(x) 0\n\
         #define __has_include_next(__x) 0\n\
         #endif\n\
         #ifdef __has_include\n\
         #error \"the __has_include check should move\"\n\
         #endif\n\
         #define HAVE_OPTIONAL __has_include(<optional.h>)\n\
         #if defined(__has_include) && HAVE_OPTIONAL\n\
         #endif\n\
         int x;\n",
    );
    assert!(probed_header_moves_the_key(
        &parsed,
        &[source],
        &include.join("optional.h")
    ));
}

/// A probe that names its header through a macro tests a name only that
/// macro's definition decides. The key cannot follow it, so the unit is
/// refused.
#[test]
fn include_shadowing_refuses_a_probe_through_a_macro() {
    for text in [
        "#if __has_include(HEADER)\n#endif\n",
        "#define HAS(h) __has_include_next(h)\n#if HAS(HEADER)\n#endif\n",
        "#define HAS(h) __has_include_next(WRAP(h))\n",
        "#define HAS(h, other) __has_include_next(h)\n",
        "#define HAS (h) __has_include(h)\n",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let (parsed, source, _) = probing_unit(temp.path(), text);
        assert!(
            digest_cc_include_shadowing(&parsed, &[source]).is_err(),
            "{text}: a probe through a macro must refuse the key"
        );
    }
}

#[test]
fn header_probe_scanner_resolves_fmt_and_xxhash_forwarding_macros() {
    for definition in [
        "#ifdef __has_include\n# define HAS(x) __has_include(x)\n#else\n# define HAS(x) 0\n#endif\n",
        "#ifndef HAS\n# ifdef __has_include\n# define HAS __has_include\n# else\n# define HAS(x) 0\n# endif\n#endif\n",
        "#define HAS_IMPL(x) NEXT(x)\n#define HAS(x) HAS_IMPL(x)\n#define NEXT __has_include_next\n",
        "#define HAS(x) __has_include(x) // forwarding\n",
        "#define HAS(x) /* forwarding\n */ __has_include(x)\n",
    ] {
        assert_eq!(
            cc_header_probes(format!("{definition}#if HAS(<optional.h>)\n#endif\n").as_bytes()),
            Some(vec![CcHeaderProbe {
                name: "optional.h".into(),
                quoted: false
            }]),
            "{definition}",
        );
    }
    assert_eq!(
        cc_header_probes(b"#define HAS(x) __has_include(x)\n"),
        Some(vec![])
    );
    assert_eq!(
        cc_header_probes(b"#define A B\n#define B A\n#if A(unknown)\n#endif\n"),
        Some(vec![])
    );
    assert_eq!(cc_header_probes(b"#define HAS OTHER\n#define OTHER HAS\n#define HAS __has_include\n#if OTHER(<optional.h>) // use\n#endif\n"), Some(vec![CcHeaderProbe { name: "optional.h".into(), quoted: false }]));
}

#[test]
fn header_probe_aliases_resolve_across_read_headers_and_keep_local_lookup_paths() {
    let temp = tempfile::tempdir().unwrap();
    let (parsed, source, include) = probing_unit(temp.path(), "#include <use.h>\n");
    let definitions = include.join("definitions.h");
    fs::write(
        &definitions,
        "#define HAS(x) IMPL(x)\n#define IMPL __has_include\n",
    )
    .unwrap();
    let sub = include.join("sub");
    fs::create_dir(&sub).unwrap();
    let use_header = sub.join("use.h");
    fs::write(&use_header, "#if HAS(\"optional.h\")\n#endif\n").unwrap();
    for inputs in [
        vec![source.clone(), use_header.clone(), definitions.clone()],
        vec![definitions.clone(), source.clone(), use_header.clone()],
    ] {
        assert!(probed_header_moves_the_key(
            &parsed,
            &inputs,
            &sub.join("optional.h")
        ));
    }
    fs::write(&use_header, "#if HAS(HEADER)\n#endif\n").unwrap();
    assert!(digest_cc_include_shadowing(&parsed, &[source, definitions, use_header]).is_err());
}

#[test]
fn header_probe_aliases_refuse_opaque_uses_and_keep_conditional_alternatives() {
    for usage in [
        "#if HAS(HEADER)",
        "#define CHECK HAS",
        "#define WRAP(x) (HAS(x))",
        "#define WRAP(x) HAS(OTHER(x))",
    ] {
        let text = format!("#define HAS(x) __has_include(x)\n{usage}\n#if CHECK(HEADER)\n");
        assert_eq!(cc_header_probes(text.as_bytes()), None, "{usage}");
    }
    let text = b"#if OPTION\n#define HAS(x) __has_include(x)\n#else\n#define HAS(x) 0\n#endif\n#if defined(HAS) && HAS(<optional.h>)\n#endif\n#undef HAS\n";
    assert_eq!(
        cc_header_probes(text),
        Some(vec![CcHeaderProbe {
            name: "optional.h".into(),
            quoted: false
        }])
    );
}

#[test]
fn header_probe_scanner_handles_digraphs_and_refuses_directive_trigraphs() {
    assert_eq!(
        cc_header_probes(b"%:define HAS(x) __has_include(x)\n%:if HAS(<optional.h>)\n%:endif\n"),
        Some(vec![CcHeaderProbe {
            name: "optional.h".into(),
            quoted: false
        }])
    );
    assert_eq!(
        cc_header_probes(b"#define HAS __has_include\n??=if HAS(<optional.h>)\n"),
        None
    );
    assert_eq!(cc_header_probes(b"#define HAS(\n"), Some(vec![]));
}

#[test]
fn header_probe_scanner_refuses_conditionals_that_can_paste_an_operator_alias() {
    for paste in ["a ## b", "a %:%: b", "a ## b ## __VA_ARGS__"] {
        let text = format!(
            "#define JOIN(a,b,...) {paste}\n#define WRAP(a,b) JOIN(a,b)\n#define HAS(x) __has_include(x)\n#if WRAP(H,AS)(<optional.h>)\n#endif\n"
        );
        assert_eq!(cc_header_probes(text.as_bytes()), None, "{paste}");
    }
    assert_eq!(
        cc_header_probes(
            b"#define JOIN(a,b) a##b\n#if JOIN(__has_,include)(<optional.h>)\n#endif\n"
        ),
        None
    );
    let text = b"#define HAS(x) __has_include(x)\n#define FEATURE(x) FIXED_PREFIX_ ## x\n#if FEATURE(ENABLED) && HAS(<optional.h>)\n#endif\n";
    assert_eq!(
        cc_header_probes(text),
        Some(vec![CcHeaderProbe {
            name: "optional.h".into(),
            quoted: false
        }])
    );
    for unrelated in ["HAS_EXTRA", "PREFIX_HAS"] {
        let text = format!(
            "#define {unrelated}(x) __has_include(x)\n#define HAS(x) 0\n#define JOIN H##AS\n#if JOIN(<optional.h>)\n#endif\n"
        );
        assert_eq!(
            cc_header_probes(text.as_bytes()),
            Some(vec![]),
            "a pasted ordinary macro must not match a probe alias by substring: {unrelated}"
        );
    }
}

#[test]
fn header_probe_scanner_binds_constant_arguments_to_token_paste_helpers() {
    let text = b"#define JOIN3(a,b,c) a##b##c\n#define INT_MAX_FOR(n) JOIN3(INT,n,_MAX)\n#define INT64_MAX 1\n#define HAS(x) __has_include(x)\n#if INT_MAX_FOR(64) && HAS(<optional.h>)\n#endif\n";
    assert_eq!(
        cc_header_probes(text),
        Some(vec![CcHeaderProbe {
            name: "optional.h".into(),
            quoted: false
        }])
    );
    let text = b"#define JOIN3(a,b,c) a##b##c\n#define INT64_MAX 1\n#define HAS(x) __has_include(x)\n#if JOIN3(INT,64,_MAX) && HAS(<optional.h>)\n#endif\n";
    assert_eq!(
        cc_header_probes(text),
        Some(vec![CcHeaderProbe {
            name: "optional.h".into(),
            quoted: false
        }])
    );
    for text in [
        "#define JOIN(a,b) a##b\n#define ARG H\n#define HAS(x) __has_include(x)\n#if JOIN(ARG,AS)(<optional.h>)\n#endif\n",
        "#define JOIN(a,b,...) a##b##__VA_ARGS__\n#define HAS(x) __has_include(x)\n#if JOIN(H,A,S,,)(<optional.h>)\n#endif\n",
        "#define JOIN(a,b) a##b\n#define JOIN(a,b) OTHER(a,b)\n#define HAS(x) __has_include(x)\n#if JOIN(X,Y)(<optional.h>)\n#endif\n",
        "#define JOIN(a,b) a##b\n#define WRAP(...) JOIN(__VA_ARGS__,AS)\n#define HAS(x) __has_include(x)\n#if WRAP(H)(<optional.h>)\n#endif\n",
        "#define JOIN(a,b) a##b\n#define WRAP($) JOIN($,AS)\n#define HAS(x) __has_include(x)\n#if WRAP(H)(<optional.h>)\n#endif\n",
        "#define JOIN$(a,b) a##b\n#define HAS(x) __has_include(x)\n#if JOIN$(H,AS)(<optional.h>)\n#endif\n",
        "#define $JOIN(a,b) a##b\n#define HAS(x) __has_include(x)\n#if $JOIN(H,AS)(<optional.h>)\n#endif\n",
    ] {
        assert_eq!(cc_header_probes(text.as_bytes()), None, "{text}");
    }
}

#[test]
fn header_probe_scanner_composes_call_only_paste_indirection() {
    let probe = Some(vec![CcHeaderProbe { name: "optional.h".into(), quoted: false }]);
    for paste in ["a##b", "a ## b"] {
        let text = format!(
            "#define CAT_INDIRECT(a, b) {paste}\n#define CAT(a, b) CAT_INDIRECT(a, b)\n#define FLAG(flag) (CAT(FLAG_INTERNAL_, flag)())\n#define FLAG_INTERNAL_ON() (1)\n#define HAS(x) __has_include(x)\n#if FLAG(ON) && HAS(<optional.h>)\n#endif\n"
        );
        assert_eq!(cc_header_probes(text.as_bytes()), probe, "{paste}");
    }
    let text = b"#define IND(a, b) a##b\n#define CAT(a, b) IND(a, b)\n#define CAT2(a, b) CAT(a, b)\n#define FLAG(f) CAT2(PFX_, f)\n#define HAS(x) __has_include(x)\n#if FLAG(ON) && HAS(<optional.h>)\n#endif\n";
    assert_eq!(cc_header_probes(text), probe, "composition is transitive");
    for text in [
        "#define IND(a, b) a##b\n#define CAT(a, b) IND(a, b)\n#define HAS(x) __has_include(x)\n#if CAT(H, AS)(<optional.h>)\n#endif\n",
        "#define IND(a, b) a##b\n#define CAT(a, b) IND(a, b)\n#define PFX H\n#define FLAG(f) CAT(PFX, f)\n#define HAS(x) __has_include(x)\n#if FLAG(AS)(<optional.h>)\n#endif\n",
        "#define IND(a, b) a##b\n#define CAT(a, b) IND(a, b)\n#define CAT(a, b) OTHER(a, b)\n#define FLAG(f) CAT(PFX_, f)\n#define HAS(x) __has_include(x)\n#if FLAG(ON)(<optional.h>)\n#endif\n",
        "#define IND(a, b) a##b\n#define IND(a, b) b##a\n#define CAT(a, b) IND(a, b)\n#define FLAG(f) CAT(PFX_, f)\n#define HAS(x) __has_include(x)\n#if FLAG(ON)(<optional.h>)\n#endif\n",
        "#define IND(x) H##x\n#define CAT(H) IND(H)\n#define HAS(x) __has_include(x)\n#if CAT(AS)(<optional.h>)\n#endif\n",
        "#define IND(a, b) a##b\n#define CAT(...) IND(__VA_ARGS__)\n#define HAS(x) __has_include(x)\n#if CAT(H, AS)(<optional.h>)\n#endif\n",
    ] {
        assert_eq!(cc_header_probes(text.as_bytes()), None, "{text}");
    }
}

#[test]
fn header_probe_macro_parameters_shadow_global_paste_helpers() {
    let text = b"#define JOIN(a,b) a##b\n#define SAFE(JOIN) (JOIN)\n#define HAS(x) __has_include(x)\n#if SAFE(1) && HAS(<optional.h>)\n#endif\n";
    assert_eq!(
        cc_header_probes(text),
        Some(vec![CcHeaderProbe {
            name: "optional.h".into(),
            quoted: false
        }])
    );
}

#[test]
fn header_probe_scanner_keeps_fixed_prefixes_on_parenthesized_paste_chains() {
    let text = b"#define HAS(x) __has_include(x)\n#define PREFIX_HAS 1\n#define CHECK(a,b) (PREFIX_ ## a ## b)\n#if CHECK(H,AS) && HAS(<optional.h>)\n#endif\n";
    assert_eq!(
        cc_header_probes(text),
        Some(vec![CcHeaderProbe {
            name: "optional.h".into(),
            quoted: false
        }])
    );
}

#[test]
fn header_probe_scanner_does_not_treat_cpp_control_flow_as_a_directive() {
    let text = b"#define JOIN(a,b) a##b\n#define HAS(x) __has_include(x)\nint HAS;\nint f(void) {\nif (JOIN(H,AS)) return 1;\nreturn 0;\n}\n#if HAS(<optional.h>)\n#endif\n";
    assert_eq!(
        cc_header_probes(text),
        Some(vec![CcHeaderProbe {
            name: "optional.h".into(),
            quoted: false
        }])
    );
}

#[test]
fn header_probe_macro_arguments_keep_nested_commas_inside_the_argument() {
    let tokens: &[&[u8]] = &[
        b"CALL", b"(", b"FN", b"(", b"1", b",", b"2", b")", b",", b"TAIL", b")",
    ];
    assert_eq!(
        cc_header_macro_use(tokens, 0).arguments,
        Some(vec![
            vec!["FN", "(", "1", ",", "2", ")"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            vec!["TAIL".to_owned()],
        ])
    );
    assert!(cc_header_macro_use(&tokens[..7], 0).arguments.is_none());
    assert!(cc_header_macro_use(&[b"BARE"], 0).arguments.is_none());
}

#[test]
fn header_probe_scanner_refuses_wrong_arity_even_in_an_inactive_branch() {
    for arguments in ["H", "", "H,AS,EXTRA"] {
        let text = format!(
            "#define JOIN(a,b) a##b\n#define HAS(x) __has_include(x)\n#if 0\n#if JOIN({arguments})(<optional.h>)\n#endif\n#endif\n"
        );
        assert_eq!(cc_header_probes(text.as_bytes()), None, "{arguments}");
    }
}

#[test]
fn header_probe_identifiers_exclude_numbers_and_literal_tokens() {
    for name in ["HAS_INCLUDE", "_HAS", "has2"] {
        assert!(cc_header_probe_identifier(name.as_bytes()), "{name}");
    }
    for token in ["", "7", "2HAS", "HAS(x)", "u8\"HAS\"", "HAS$", ","] {
        assert!(!cc_header_probe_identifier(token.as_bytes()), "{token}");
    }
}

#[test]
fn header_probe_aliases_from_compiler_definitions_follow_header_availability() {
    let temp = tempfile::tempdir().unwrap();
    let (mut parsed, source, include) =
        probing_unit(temp.path(), "#if HAS(<optional.h>)\n#endif\n");
    for (name, value) in [("HAS", "__has_include"), ("HAS(x)", "__has_include(x)")] {
        parsed.defines = vec![(name.into(), Some(value.into()))];
        assert!(probed_header_moves_the_key(
            &parsed,
            std::slice::from_ref(&source),
            &include.join("optional.h")
        ));
    }
    fs::write(&source, "#if HAVE\n#endif\n").unwrap();
    parsed.defines = vec![("HAVE".into(), Some("__has_include(<optional.h>)".into()))];
    assert!(probed_header_moves_the_key(
        &parsed,
        std::slice::from_ref(&source),
        &include.join("optional.h")
    ));
    let sub = temp.path().join("elsewhere");
    fs::create_dir(&sub).unwrap();
    let header = sub.join("probe.h");
    fs::write(&header, "#if HAVE\n#endif\n").unwrap();
    parsed.defines = vec![("HAVE".into(), Some("__has_include(\"optional.h\")".into()))];
    assert!(digest_cc_include_shadowing(&parsed, &[source.clone(), header]).is_err());
    fs::write(&source, "#if HAS(HEADER)\n#endif\n").unwrap();
    parsed.defines = vec![("HAS(x)".into(), Some("__has_include(x)".into()))];
    assert!(digest_cc_include_shadowing(&parsed, &[source]).is_err());
}

#[test]
fn header_probe_scanner_refuses_quoted_probes_inside_macro_bodies() {
    for body in ["__has_include(\"optional.h\")", "HAS(\"optional.h\")"] {
        let text =
            format!("#define HAS(x) __has_include(x)\n#define HAVE {body}\n#if HAVE\n#endif\n");
        assert!(cc_header_probes(text.as_bytes()).is_none(), "{body}");
    }
}

#[test]
fn header_probe_scanner_keeps_each_probe_in_an_expression() {
    for text in [
        "#if __has_include(\"first.h\") || __has_include(<second.h>)\n",
        "#if __has_include_next(\"first.h\") && __has_include(<second.h>)\n",
    ] {
        assert_eq!(
            cc_header_probes(text.as_bytes()),
            Some(vec![
                CcHeaderProbe {
                    name: "first.h".into(),
                    quoted: true,
                },
                CcHeaderProbe {
                    name: "second.h".into(),
                    quoted: false,
                },
            ]),
            "{text}",
        );
    }
}

#[test]
fn header_probe_feature_tests_after_other_conditions_are_not_probes() {
    for feature in [
        "(FEATURE > 1) && defined(__has_include)",
        "(FEATURE > 1) && defined __has_include",
        "(FEATURE > 1) && defined(__has_include_next)",
    ] {
        let text = format!("#if {feature} && __has_include(<optional.h>)\n#endif\n");
        assert_eq!(
            cc_header_probes(text.as_bytes()),
            Some(vec![CcHeaderProbe {
                name: "optional.h".into(),
                quoted: false
            }]),
            "{feature}"
        );
    }
}

#[test]
fn header_probe_scanner_does_not_treat_arithmetic_as_comments() {
    for text in [
        "#if 4 / 2 && __has_include(<optional.h>)\n",
        "#if 2*2 && __has_include(<optional.h>)\n",
    ] {
        assert_eq!(
            cc_header_probes(text.as_bytes()),
            Some(vec![CcHeaderProbe {
                name: "optional.h".into(),
                quoted: false,
            }]),
            "{text}",
        );
    }
}

#[test]
fn header_probe_scanner_refuses_empty_or_multiline_names() {
    for text in [
        "#if __has_include(\"\")\n",
        "#if __has_include(<>)\n",
        "#if __has_include(\"first\nsecond.h\")\n",
        "#if __has_include(<first\nsecond.h>)\n",
    ] {
        assert_eq!(cc_header_probes(text.as_bytes()), None, "{text}");
    }
}

#[test]
fn header_probe_scanner_reads_tokens_and_comments() {
    let text = br##"// __has_include(MACRO)
        /* __has_include(OTHER) */
        const char *s = "__has_include(STRING)";
        const char *r = R"tag(__has_include(RAW))tag";
        int prefix__has_include(int);
        # /* comment */ define __has_include(x) 0
        #if defined /* feature */ (__has_include)
        #if __has_include /* gap */ ( /* arg */ <a.h> /* close */ )
        #elif __has_include_next("b.h")
        #endif
    "##;
    assert_eq!(
        cc_header_probes(text),
        Some(vec![
            CcHeaderProbe {
                name: "a.h".into(),
                quoted: false
            },
            CcHeaderProbe {
                name: "b.h".into(),
                quoted: true
            },
        ])
    );
    for text in [
        "#define CHECK __has_include\n#if CHECK(HEADER)\n",
        "#if __has_include(/* comment */ HEADER)\n",
        "#if __has_include(\"unterminated)\n",
        "#if __has_include(<bad.h> EXTRA)\n",
        "#if __has_inc??/\nlude(<optional.h>)\n",
    ] {
        assert_eq!(cc_header_probes(text.as_bytes()), None, "{text}");
    }
}

#[test]
fn quoted_probe_outside_user_dirs_and_relocated_probe_have_the_same_resolution() {
    let _lock = crate::test_support::process_state_test_lock();
    let temp = tempfile::tempdir().unwrap();
    let mut digests = Vec::new();
    for copy in ["a", "b"] {
        let root = temp.path().join(copy);
        fs::create_dir_all(&root).unwrap();
        let (parsed, source, _) = probing_unit(&root, "int x;\n");
        let elsewhere = root.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let header = elsewhere.join("probe.h");
        fs::write(&header, "#if __has_include(\"optional.h\")\n#endif\n").unwrap();
        let inputs = [source, header];
        let names =
            cc_shadowing_names(&parsed, &inputs, &[], &crate::cache_key::FileHasher::new()).unwrap();
        let before = digest_cc_shadowing_names(&parsed, &names).unwrap();
        let optional = elsewhere.join("optional.h");
        fs::write(&optional, "#define VALUE 23\n").unwrap();
        let after = digest_cc_shadowing_names(&parsed, &names).unwrap();
        assert_ne!(
            before, after,
            "quoted probes search the enclosing header's directory"
        );
        fs::write(&optional, "#define VALUE 31\n").unwrap();
        assert_eq!(
            after,
            digest_cc_shadowing_names(&parsed, &names).unwrap(),
            "availability alone does not depend on header contents"
        );
        digests.push((before, after));
    }
    assert_eq!(
        digests[0], digests[1],
        "local lookup paths must not bind a portable key"
    );
}

#[test]
fn include_next_notices_a_later_candidate_even_when_the_first_still_exists() {
    let _lock = crate::test_support::process_state_test_lock();
    let temp = tempfile::tempdir().unwrap();
    let (mut parsed, source, first) = probing_unit(
        temp.path(),
        "#if __has_include_next(<optional.h>)\n#endif\n",
    );
    let later = temp.path().join("later");
    fs::create_dir(&later).unwrap();
    parsed.includes.push(later.clone());
    fs::write(first.join("optional.h"), "int x;\n").unwrap();
    let names =
        cc_shadowing_names(&parsed, &[source], &[], &crate::cache_key::FileHasher::new()).unwrap();
    let before = digest_cc_shadowing_names(&parsed, &names).unwrap();
    fs::write(later.join("optional.h"), "int y;\n").unwrap();
    assert_ne!(before, digest_cc_shadowing_names(&parsed, &names).unwrap());
}

#[cfg(unix)]
#[test]
fn a_probe_rechecks_a_symlink_whose_target_appears_after_the_key() {
    let _lock = crate::test_support::process_state_test_lock();
    let temp = tempfile::tempdir().unwrap();
    let (parsed, source, include) =
        probing_unit(temp.path(), "#if __has_include(<optional.h>)\n#endif\n");
    let target = temp.path().join("target");
    std::os::unix::fs::symlink(&target, include.join("optional.h")).unwrap();
    let names =
        cc_shadowing_names(&parsed, &[source], &[], &crate::cache_key::FileHasher::new()).unwrap();
    let (digest, stamps) = digest_cc_shadowing_names_stamped(&parsed, &names, None).unwrap();
    assert!(
        stamps.is_none(),
        "a directory stamp cannot prove symlink target availability"
    );
    let compiler = CcCompiler::new();
    compiler
        .pending_include_dir_digest
        .replace(Some(PendingIncludeDirDigest {
            digest,
            names: Some(names),
            stamps,
        }));
    assert!(compiler.include_dir_names_still_match(&parsed));
    fs::write(&target, "int value;\n").unwrap();
    assert!(!compiler.include_dir_names_still_match(&parsed));
}

#[cfg(unix)]
#[test]
fn header_probe_availability_preserves_filesystem_errors() {
    let temp = tempfile::tempdir().unwrap();
    let link = temp.path().join("loop");
    std::os::unix::fs::symlink(&link, &link).unwrap();
    let nested = link.join("optional.h");
    for candidate in [&link, &nested] {
        assert!(
            cc_header_probe_available(candidate, None).is_err(),
            "a symlink loop is not a missing header: {}",
            candidate.display(),
        );
    }
}

#[test]
fn a_header_appearing_during_key_discovery_blocks_publication_without_reading_it() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("optional.h");
    let mut hasher = crate::cache_key::FileHasher::new();
    hasher.arm_too_new_guard(1, 0);
    assert!(!cc_header_probe_available(&path, Some(&hasher)).unwrap());
    assert!(!hasher.inputs_changed_since_keyed());
    fs::write(&path, "#define VALUE 23\n").unwrap();
    assert!(cc_header_probe_available(&path, Some(&hasher)).unwrap());
    assert!(hasher.inputs_changed_since_keyed());
    assert_eq!(hasher.stats().bytes_hashed, 0);
}

#[cfg(unix)]
#[test]
fn a_new_symlink_to_an_old_header_also_blocks_memo_publication() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("old.h");
    let link = temp.path().join("optional.h");
    fs::write(&target, "int value;\n").unwrap();
    crate::test_support::settle_writes(&[&target]);
    let mut hasher = crate::cache_key::FileHasher::new();
    hasher.arm_too_new_guard(crate::cache_key::stamp_clock_ns(), 0);
    assert!(cc_header_probe_available(&target, Some(&hasher)).unwrap());
    assert!(!hasher.inputs_changed_since_keyed());
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(cc_header_probe_available(&link, Some(&hasher)).unwrap());
    assert!(hasher.inputs_changed_since_keyed());
    assert_eq!(hasher.stats().bytes_hashed, 0);
}

#[test]
fn include_dir_digest_changes_when_an_earlier_dir_gains_a_header() {
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    fs::write(second.join("header.h"), "#define A 1\n").unwrap();
    let source = temp.path().join("unit.c");
    fs::write(&source, "#include \"header.h\"\nint x;\n").unwrap();

    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        first.to_str().unwrap(),
        "-I",
        second.to_str().unwrap(),
    ]))
    .unwrap();
    let before = digest_cc_include_dir_names(&parsed).unwrap();
    fs::write(first.join("header.h"), "#define A 2\n").unwrap();
    let after = digest_cc_include_dir_names(&parsed).unwrap();
    assert_ne!(
        before, after,
        "a header appearing in an earlier -I dir must change the name digest"
    );
}

#[test]
fn include_dir_digest_ignores_object_and_dep_files() {
    let temp = tempfile::tempdir().unwrap();
    let include = temp.path().join("inc");
    fs::create_dir(&include).unwrap();
    fs::write(include.join("header.h"), "int h;\n").unwrap();
    let source = temp.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        include.to_str().unwrap(),
    ]))
    .unwrap();
    let before = digest_cc_include_dir_names(&parsed).unwrap();
    fs::write(include.join("header.o"), "obj").unwrap();
    fs::write(include.join("header.obj"), "obj").unwrap();
    fs::write(include.join("header.d"), "deps").unwrap();
    fs::write(include.join("header.pp"), "deps").unwrap();
    fs::write(include.join("libfoo.a"), "ar").unwrap();
    let after = digest_cc_include_dir_names(&parsed).unwrap();
    assert_eq!(
        before, after,
        "sibling compile products must not churn the key"
    );
}

#[test]
fn include_dir_digest_overflow_is_fail_closed() {
    let temp = tempfile::tempdir().unwrap();
    let include = temp.path().join("inc");
    fs::create_dir(&include).unwrap();
    for i in 0..3 {
        fs::write(include.join(format!("h{i}.h")), "int h;\n").unwrap();
    }
    let source = temp.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        include.to_str().unwrap(),
    ]))
    .unwrap();
    let err = digest_cc_include_dir_names_capped(&parsed, 2).unwrap_err();
    assert!(
        err.to_string().contains("exceeded 2"),
        "overflow must fail closed, got {err}"
    );
}

#[test]
fn include_dir_digest_tracks_iquote_dirs() {
    let temp = tempfile::tempdir().unwrap();
    let quote = temp.path().join("quote");
    fs::create_dir(&quote).unwrap();
    let source = temp.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-iquote",
        quote.to_str().unwrap(),
    ]))
    .unwrap();
    let before = digest_cc_include_dir_names(&parsed).unwrap();
    fs::write(quote.join("local.h"), "int q;\n").unwrap();
    let after = digest_cc_include_dir_names(&parsed).unwrap();
    assert_ne!(
        before, after,
        "-iquote dirs must participate in the name digest"
    );
}

#[test]
fn cc_flag_dir_values_reads_separated_and_equals_forms() {
    let rest = [
        "-iquote".to_string(),
        "/q".to_string(),
        "-isystem=/sys".to_string(),
        "-isysroot".to_string(),
        "/sdk".to_string(),
        "-isystem=".to_string(),
    ];
    assert_eq!(cc_flag_dir_values(&rest, "-iquote"), ["/q"]);
    assert_eq!(cc_flag_dir_values(&rest, "-isystem"), ["/sys"]);
    assert_eq!(cc_flag_dir_values(&rest, "-isysroot"), ["/sdk"]);
    assert!(cc_flag_dir_values(&rest, "-idirafter").is_empty());
}

#[test]
fn cc_flag_dir_values_reads_the_joined_form() {
    let rest = [
        "-isystem/sys/one".to_string(),
        "-isystem".to_string(),
        "/sys/two".to_string(),
        "-iquote/q".to_string(),
        "-isysroot/sdk".to_string(),
        "-isystem-after".to_string(),
        "/after".to_string(),
    ];
    assert_eq!(
        cc_flag_dir_values(&rest, "-isystem"),
        ["/sys/one", "/sys/two"]
    );
    assert_eq!(cc_flag_dir_values(&rest, "-iquote"), ["/q"]);
    assert_eq!(cc_flag_dir_values(&rest, "-isysroot"), ["/sdk"]);
}

#[test]
fn joined_quote_and_after_dirs_can_start_with_a_hyphen() {
    let rest = s(&["-iquote-headers", "-idirafter-after", "-isystem-after"]);
    assert_eq!(cc_flag_dir_values(&rest, "-iquote"), ["-headers"]);
    assert_eq!(cc_flag_dir_values(&rest, "-idirafter"), ["-after"]);
    assert!(cc_flag_dir_values(&rest, "-isystem").is_empty());
}

#[test]
fn joined_quote_dir_with_a_hyphen_tracks_shadowing() {
    let _lock = crate::test_support::process_state_test_lock();
    let shadowing_digest = |parsed: &CcArgs, inputs: &[PathBuf]| {
        let names = cc_shadowing_names(parsed, inputs, &[], &crate::cache_key::FileHasher::new())?;
        digest_cc_shadowing_names(parsed, &names)
    };
    // A relative joined value must begin with `-` to exercise this spelling.
    // Use a unique directory in the current directory without changing the
    // process cwd, which would race other tests.
    let quote = tempfile::Builder::new()
        .prefix("-headers-")
        .tempdir_in(".")
        .unwrap();
    let quote_name = quote.path().file_name().unwrap().to_str().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let fallback = temp.path().join("fallback");
    fs::create_dir(&fallback).unwrap();
    let read = fallback.join("header.h");
    let source = temp.path().join("unit.c");
    fs::write(&read, "#define VALUE 1\n").unwrap();
    fs::write(&source, "#include \"header.h\"\nint x = VALUE;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        &format!("-iquote{quote_name}"),
        "-I",
        fallback.to_str().unwrap(),
    ]))
    .unwrap();
    assert!(parsed.refuse_reasons(&[]).is_empty());
    let inputs = vec![source.clone(), read.clone()];
    let before = shadowing_digest(&parsed, &inputs).unwrap();
    let walked_before = digest_cc_include_dir_names(&parsed).unwrap();

    let shadow = quote.path().join("header.h");
    fs::write(&shadow, "#define VALUE 2\n").unwrap();
    assert_ne!(
        shadowing_digest(&parsed, &inputs).unwrap(),
        before,
        "a joined quote directory must invalidate an old header resolution"
    );
    assert_ne!(
        digest_cc_include_dir_names(&parsed).unwrap(),
        walked_before,
        "the fallback directory walk must include the joined quote directory"
    );
    assert_eq!(fs::read_to_string(&read).unwrap(), "#define VALUE 1\n");
    fs::remove_file(shadow).unwrap();
    assert_eq!(shadowing_digest(&parsed, &inputs).unwrap(), before);
    assert_eq!(digest_cc_include_dir_names(&parsed).unwrap(), walked_before);
}

#[test]
fn joined_include_dir_flags_are_not_refused() {
    // Build scripts pass `-isystem<dir>` through `cc::Build::flag`; every
    // such compile passed through as an unsupported flag.
    for flag in [
        "-isystem/opt/libcxx/include",
        "-isystemrelative/include",
        "-iquote/opt/q",
        "-iquote-headers",
        "-idirafter/opt/after",
        "-idirafter-headers",
    ] {
        let descs = refuse_descriptions(&["clang++", "-c", flag, "a.cc"]);
        assert!(
            !descs.iter().any(|d| d.contains("unsupported flag")),
            "{flag} is an include directory, got: {descs:?}"
        );
    }
    // clang's `-isystem-after` is another flag, not `-isystem` joined to
    // `-after`, and GCC reads `-isystem=<dir>` relative to the sysroot.
    for args in [
        ["clang++", "-c", "-isystem-after", "/opt/a", "a.cc"],
        ["clang++", "-c", "-isystem=/opt/a", "-DX", "a.cc"],
        ["clang++", "-c", "-iquote=/opt/q", "-DX", "a.cc"],
        ["clang++", "-c", "-idirafter=/opt/d", "-DX", "a.cc"],
    ] {
        let descs = refuse_descriptions(&args);
        assert!(
            descs.iter().any(|d| d.contains("unsupported flag")),
            "{args:?} must still refuse, got: {descs:?}"
        );
    }
}

#[test]
fn joined_sysroot_indirect_include_dirs_stay_refused() {
    // These are literal argv values, not environment-variable substitutions.
    // GCC resolves `$SYSROOT` relative to its sysroot; kache does not model
    // that search directory in its shadowing checks.
    for flag in [
        "-isystem$SYSROOT/include",
        "-iquote$SYSROOT/include",
        "-idirafter$SYSROOT/include",
    ] {
        for compiler in ["gcc", "clang"] {
            let descs = refuse_descriptions(&[compiler, "-c", flag, "a.c"]);
            assert!(
                descs.iter().any(|d| d.contains("unsupported flag")),
                "{compiler} {flag} must refuse, got: {descs:?}"
            );
        }
    }
}

#[test]
fn include_dir_digest_isystem_on_source_dir_is_exempt() {
    let _lock = crate::test_support::process_state_test_lock();
    let temp = tempfile::tempdir().unwrap();
    let srcdir = temp.path().join("src");
    fs::create_dir(&srcdir).unwrap();
    let source = srcdir.join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    for include_args in [
        s(&["-isystem", srcdir.to_str().unwrap()]),
        vec![format!("-isystem{}", srcdir.display())],
    ] {
        let mut argv = s(&["cc", "-c", source.to_str().unwrap()]);
        argv.extend(include_args);
        let parsed = CcArgs::parse(&argv).unwrap();
        let before = digest_cc_include_dir_names(&parsed).unwrap();
        let header = srcdir.join("next_to_source.h");
        fs::write(&header, "int n;\n").unwrap();
        let after = digest_cc_include_dir_names(&parsed).unwrap();
        assert_eq!(
            before, after,
            "-isystem on the source directory must exempt names next to the source: {argv:?}"
        );
        fs::remove_file(header).unwrap();
    }
}

#[test]
fn include_dir_digest_missing_dir_is_empty_not_an_error() {
    let temp = tempfile::tempdir().unwrap();
    let missing = temp.path().join("no-such-inc");
    let source = temp.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        missing.to_str().unwrap(),
    ]))
    .unwrap();
    let missing_digest = digest_cc_include_dir_names(&parsed)
        .expect("ENOENT include dir must hash as empty, not fail closed");
    let empty = temp.path().join("empty-inc");
    fs::create_dir(&empty).unwrap();
    let with_empty = CcArgs::parse(&s(&["cc", "-c", source.to_str().unwrap(), "-I", empty.to_str().unwrap()])).unwrap();
    assert_eq!(missing_digest, digest_cc_include_dir_names(&with_empty).unwrap());
    fs::write(empty.join("h.h"), "int h;\n").unwrap();
    assert_ne!(missing_digest, digest_cc_include_dir_names(&with_empty).unwrap());
}

#[test]
fn include_dir_digest_accepts_a_walk_that_hits_the_cap_exactly() {
    let temp = tempfile::tempdir().unwrap();
    let include = temp.path().join("inc");
    fs::create_dir(&include).unwrap();
    for i in 0..2 {
        fs::write(include.join(format!("h{i}.h")), "int h;\n").unwrap();
    }
    // Source lives in the include dir so the walk is one directory:
    // unit.c + two headers = 3 names.
    let source = include.join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        include.to_str().unwrap(),
    ]))
    .unwrap();
    digest_cc_include_dir_names_capped(&parsed, 3)
        .expect("a walk of exactly `cap` names must succeed");
}

#[test]
fn include_dir_digest_counts_nested_directories_toward_the_cap() {
    let temp = tempfile::tempdir().unwrap();
    let srcdir = temp.path().join("src");
    let include = temp.path().join("inc");
    let nested = include.join("nested");
    fs::create_dir_all(&srcdir).unwrap();
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("h.h"), "int h;\n").unwrap();
    let source = srcdir.join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        include.to_str().unwrap(),
    ]))
    .unwrap();
    // source parent (unit.c) + include subdir + nested header = 3 names.
    // Cap 2 must overflow, including if the subdir increment is mutated
    // to `*=` (which would otherwise stay under the cap).
    let err = digest_cc_include_dir_names_capped(&parsed, 2).unwrap_err();
    assert!(
        err.to_string().contains("exceeded 2"),
        "the nested directory itself must count, got {err}"
    );
}

#[test]
fn include_dir_digest_counts_an_empty_subdir_at_exact_cap() {
    let temp = tempfile::tempdir().unwrap();
    let include = temp.path().join("inc");
    fs::create_dir_all(include.join("empty")).unwrap();
    fs::write(include.join("h.h"), "int h;\n").unwrap();
    let source = include.join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        include.to_str().unwrap(),
    ]))
    .unwrap();
    // unit.c + h.h + empty/ = 3 names. Cap 3 must succeed; `>= cap`
    // on the subdir increment would overflow one too early.
    digest_cc_include_dir_names_capped(&parsed, 3)
        .expect("file + empty subdir at exact cap must succeed");
}

#[test]
fn include_dir_digest_ignores_empty_sdkroot() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let env = InvocationEnv::from_parts(
        std::iter::empty::<(String, String)>(),
        Some(temp.path().to_path_buf()),
        None,
        temp.path().to_path_buf(),
    );
    let mut parsed = CcArgs::parse_for(&s(&["cc", "-c", source.to_str().unwrap()]), &env).unwrap();
    let unset = digest_cc_include_dir_names(&parsed).unwrap();
    parsed.invocation_env.set("SDKROOT", "");
    let empty = digest_cc_include_dir_names(&parsed).unwrap();
    assert_eq!(
        unset, empty,
        "empty SDKROOT must not become an include root"
    );
}

#[test]
fn include_dir_digest_exempts_an_existing_sdkroot_directory() {
    let _lock = crate::test_support::process_state_test_lock();
    let temp = tempfile::tempdir().unwrap();
    let sdk = temp.path().join("sdk");
    let srcdir = temp.path().join("src");
    fs::create_dir(&sdk).unwrap();
    fs::create_dir(&srcdir).unwrap();
    let source = srcdir.join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    unsafe { std::env::set_var("SDKROOT", &sdk) };
    let parsed = CcArgs::parse(&s(&["cc", "-c", source.to_str().unwrap()])).unwrap();
    let before = digest_cc_include_dir_names(&parsed).unwrap();
    fs::write(sdk.join("sdk.h"), "int s;\n").unwrap();
    let after = digest_cc_include_dir_names(&parsed).unwrap();
    unsafe { std::env::remove_var("SDKROOT") };
    assert_eq!(
        before, after,
        "headers under SDKROOT must not change the user include-dir digest"
    );
}

#[test]
fn include_dir_names_still_match_is_false_without_a_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&["cc", "-c", source.to_str().unwrap()])).unwrap();
    assert!(
        !CcCompiler::new().include_dir_names_still_match(&parsed),
        "no key snapshot means the names must not be treated as matching"
    );
}

#[test]
fn include_dir_digest_skips_isystem_roots() {
    let temp = tempfile::tempdir().unwrap();
    let system = temp.path().join("sys");
    let user = temp.path().join("inc");
    let srcdir = temp.path().join("src");
    fs::create_dir(&system).unwrap();
    fs::create_dir(&user).unwrap();
    fs::create_dir(&srcdir).unwrap();
    fs::write(user.join("user.h"), "int u;\n").unwrap();
    let source = srcdir.join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        user.to_str().unwrap(),
        "-isystem",
        system.to_str().unwrap(),
    ]))
    .unwrap();
    let before = digest_cc_include_dir_names(&parsed).unwrap();
    fs::write(system.join("shadow.h"), "int s;\n").unwrap();
    let after = digest_cc_include_dir_names(&parsed).unwrap();
    assert_eq!(before, after, "-isystem roots must stay exempt");
}

/// A directory we cannot stat into is not the same as one that does not
/// have the header. ENOENT and ENOTDIR (an intermediate path component
/// is a file) mean absent; anything else leaves the resolution unknown,
/// and an unknown shadowing order must refuse rather than key as if the
/// search had reached the end.
#[cfg(unix)]
#[test]
fn include_dir_resolution_separates_absent_from_unreadable() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root ignores directory modes");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    fs::write(second.join("shadow.h"), "int s;\n").unwrap();
    let dirs = vec![first.clone(), second.clone()];
    let name = Path::new("shadow.h");

    assert_eq!(
        cc_first_include_dir_providing(&dirs, name).unwrap(),
        Some(1),
        "an empty first dir is genuinely absent, so the search goes on"
    );
    assert_eq!(
        cc_first_include_dir_providing(&dirs, Path::new("nowhere.h")).unwrap(),
        None,
        "no dir providing the name is an answer in itself"
    );

    // The same search, with the first directory unreadable rather than
    // empty, must not silently arrive at the second one.
    fs::set_permissions(&first, fs::Permissions::from_mode(0o000)).unwrap();
    let blocked = cc_first_include_dir_providing(&dirs, name);
    fs::set_permissions(&first, fs::Permissions::from_mode(0o755)).unwrap();
    let err = blocked.expect_err("an unreadable include dir must fail closed");
    assert!(err.to_string().contains("unreadable"), "got {err}");
}

#[test]
fn include_dir_resolution_skips_when_an_intermediate_component_is_a_file() {
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    // Firefox: dist/system_wrappers/private is a *file*, so looking up
    // private/pprio.h in that include dir is ENOTDIR, not ENOENT.
    fs::write(first.join("private"), "not a directory\n").unwrap();
    let header_dir = second.join("private");
    fs::create_dir(&header_dir).unwrap();
    fs::write(header_dir.join("pprio.h"), "int pprio;\n").unwrap();
    let dirs = vec![first, second];
    let name = Path::new("private/pprio.h");

    assert_eq!(
        cc_first_include_dir_providing(&dirs, name).unwrap(),
        Some(1),
        "ENOTDIR on an intermediate component must skip to the next dir"
    );
}

#[cfg(unix)]
#[test]
fn include_dir_digest_unreadable_dir_is_fail_closed() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root ignores directory modes");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let include = temp.path().join("inc");
    fs::create_dir(&include).unwrap();
    fs::set_permissions(&include, fs::Permissions::from_mode(0o000)).unwrap();
    let source = temp.path().join("unit.c");
    fs::write(&source, "int x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        include.to_str().unwrap(),
    ]))
    .unwrap();
    let err = digest_cc_include_dir_names(&parsed);
    fs::set_permissions(&include, fs::Permissions::from_mode(0o755)).unwrap();
    let err = err.expect_err("unreadable -I dir must fail closed");
    assert!(err.to_string().contains("unreadable"), "got {err}");
}

#[cfg(unix)]
#[test]
fn shadowing_header_changes_cc_cache_key() {
    let temp = tempfile::tempdir().unwrap();
    let (compiler, fake_cc, source) = include_dir_test_compiler(temp.path());
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    fs::write(second.join("header.h"), "#define A 1\n").unwrap();
    let output = temp.path().join("unit.o");
    let parse = || {
        compiler
            .parse(&[
                fake_cc.to_string_lossy().into_owned(),
                "-c".to_string(),
                source.to_string_lossy().into_owned(),
                "-o".to_string(),
                output.to_string_lossy().into_owned(),
                "-I".to_string(),
                first.to_string_lossy().into_owned(),
                "-I".to_string(),
                second.to_string_lossy().into_owned(),
            ])
            .unwrap()
    };
    let (file_hasher, cache) = include_dir_key_ctx(temp.path());
    let path_normalizer = crate::path_normalizer::PathNormalizer::empty();
    let ctx = KeyCtx {
        invocation_env: &crate::invocation::InvocationEnv::capture(),
        file_hasher: &file_hasher,
        path_normalizer: &path_normalizer,
        cache_dir: &cache,
        key_salt: None,
        key_env_vars: &[],
        extra_inputs_digest: None,
        build_script_inputs_digest: None,
    };
    let before = compiler.key_for_test(&parse(), &ctx);
    fs::write(first.join("header.h"), "#define A 2\n").unwrap();
    let after = compiler.key_for_test(&parse(), &ctx);
    assert_ne!(
        before, after,
        "a shadowing header must change the cc key even when preprocess output is unchanged"
    );
    assert!(compiler.include_dir_names_still_match(&parse()));
}

/// Set a directory's mtime ten seconds back, so it reads as settled.
#[cfg(unix)]
fn settle(dir: &Path) {
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
    fs::File::open(dir).unwrap().set_modified(past).unwrap();
}

/// The store-time recheck trusts the stamps of settled directories, and
/// a header added after the key moves its directory's stamp, so the
/// recheck still refuses the store.
#[cfg(unix)]
#[test]
fn a_stamped_recheck_notices_a_header_added_after_the_key() {
    let _lock = crate::test_support::process_state_test_lock();
    let temp = tempfile::tempdir().unwrap();
    let first = temp.path().join("first");
    let second = temp.path().join("second");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let read = second.join("header.h");
    fs::write(&read, "#define A 1\n").unwrap();
    let source = temp.path().join("unit.c");
    fs::write(&source, "#include \"header.h\"\nint x;\n").unwrap();
    let parsed = CcArgs::parse(&s(&[
        "cc",
        "-c",
        source.to_str().unwrap(),
        "-I",
        first.to_str().unwrap(),
        "-I",
        second.to_str().unwrap(),
    ]))
    .unwrap();
    let names = cc_shadowing_names(
        &parsed,
        &[source.clone(), read],
        &[],
        &crate::cache_key::FileHasher::new(),
    )
    .unwrap();
    let compiler = CcCompiler::new();
    let key = |compiler: &CcCompiler| {
        let (digest, stamps) = digest_cc_shadowing_names_stamped(&parsed, &names, None).unwrap();
        let stamped = stamps.is_some();
        compiler
            .pending_include_dir_digest
            .replace(Some(PendingIncludeDirDigest {
                digest,
                names: Some(names.clone()),
                stamps,
            }));
        stamped
    };

    assert!(!key(&compiler), "just-created directories cannot vouch");
    assert!(compiler.include_dir_names_still_match(&parsed));

    for dir in [&first, &second, &temp.path().to_path_buf()] {
        settle(dir);
    }
    assert!(
        key(&compiler),
        "settled directories vouch for their listings"
    );
    assert!(compiler.include_dir_names_still_match(&parsed));

    fs::write(first.join("header.h"), "#define A 2\n").unwrap();
    assert!(
        !compiler.include_dir_names_still_match(&parsed),
        "a shadowing header added after the key must refuse the store"
    );
}

#[test]
fn a_listing_settles_strictly_after_two_seconds() {
    assert_eq!(CC_LISTING_SETTLED_NS, 2_000_000_000);
    let read_at = 10_000_000_000;
    assert!(!cc_listing_settled(
        read_at - CC_LISTING_SETTLED_NS,
        read_at
    ));
    assert!(cc_listing_settled(
        read_at - CC_LISTING_SETTLED_NS - 1,
        read_at
    ));
}

/// A stamp holds while its directory is untouched, and an absent
/// directory's stamp breaks when the directory appears.
#[cfg(unix)]
#[test]
fn listing_stamps_break_on_any_entry_change() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("include");
    let absent = CcListingStamp::take(&dir).unwrap();
    assert_eq!(absent, CcListingStamp::Absent);
    assert!(absent.holds(&dir), "still absent");
    // A path that cannot be a directory is not \"absent\": no stamp.
    let file = temp.path().join("file");
    fs::write(&file, "").unwrap();
    assert_eq!(CcListingStamp::take(&file.join("sub")), None);
    fs::create_dir(&dir).unwrap();
    assert!(!absent.holds(&dir));
    assert!(CcListingStamp::take(&dir).is_none(), "modified just now");

    fs::write(dir.join("a.h"), "").unwrap();
    settle(&dir);
    let stamp = CcListingStamp::take(&dir).unwrap();
    assert!(stamp.holds(&dir));
    fs::remove_file(dir.join("a.h")).unwrap();
    assert!(!stamp.holds(&dir));
}

/// The case probe agrees with the filesystem, and a listing it cannot
/// probe keeps the case-folded names.
#[test]
fn a_directory_listing_probes_its_case_sensitivity() {
    let temp = tempfile::tempdir().unwrap();
    let names = |entries: &[&str]| -> foldhash::HashSet<std::ffi::OsString> {
        entries.iter().map(std::ffi::OsString::from).collect()
    };
    fs::write(temp.path().join("Foo.h"), "").unwrap();
    assert_eq!(
        CcDirectoryListing::case_sensitive(temp.path(), &names(&["Foo.h"])),
        temp.path().join("fOO.H").symlink_metadata().is_err()
    );
    assert!(!CcDirectoryListing::case_sensitive(
        temp.path(),
        &names(&["12", "3"])
    ));
    assert!(!CcDirectoryListing::case_sensitive(
        temp.path(),
        &names(&["a.h", "A.H"])
    ));
    let listing = CcDirectoryListing::read(temp.path()).unwrap().unwrap();
    assert_eq!(
        listing.folded.is_some(),
        temp.path().join("fOO.H").symlink_metadata().is_ok()
    );
}

/// The case-folded fallback asks the filesystem only about a name whose
/// spelling differs from the listing, and treats "not there" as absence.
#[test]
fn directory_listings_confirm_a_case_folded_match_with_the_filesystem() {
    let dir = tempfile::tempdir().unwrap();
    let include = dir.path().join("include");
    std::fs::create_dir(&include).unwrap();
    std::fs::write(include.join("Foo.h"), "").unwrap();
    let mut listings = CcDirectoryListings::default();
    assert!(listings.contains(&include, OsStr::new("Foo.h")).unwrap());
    assert!(!listings.contains(&include, OsStr::new("bar.h")).unwrap());
    let folded = listings.contains(&include, OsStr::new("foo.h")).unwrap();
    assert_eq!(
        folded,
        include.join("foo.h").symlink_metadata().is_ok(),
        "only a case-insensitive filesystem provides foo.h"
    );
    assert!(
        !listings
            .contains(&dir.path().join("absent"), OsStr::new("Foo.h"))
            .unwrap(),
        "an absent directory provides nothing"
    );
    assert_eq!(
        cc_first_include_dir_providing_cached(
            &[dir.path().join("absent"), include.clone()],
            Path::new("Foo.h"),
            &mut listings
        )
        .unwrap(),
        Some(1)
    );
    assert_eq!(
        cc_first_include_dir_providing_cached(
            std::slice::from_ref(&include),
            Path::new("sub/Foo.h"),
            &mut listings
        )
        .unwrap(),
        None,
        "the parent joins the directory before the listing is taken"
    );
}

#[cfg(unix)]
#[test]
fn an_unreadable_case_folded_candidate_is_an_error_not_an_absence() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("skipped: root ignores directory modes");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let include = dir.path().join("include");
    std::fs::create_dir(&include).unwrap();
    std::fs::write(include.join("Foo.h"), "").unwrap();
    // A listing with case-folded names, as a case-insensitive directory
    // gets, so the stat that confirms a folded match runs on any host.
    let listing = CcDirectoryListing {
        names: [std::ffi::OsString::from("Foo.h")].into_iter().collect(),
        folded: Some(["foo.h".to_string()].into_iter().collect()),
    };
    assert!(listing.provides(&include, OsStr::new("Foo.h")).unwrap());
    std::fs::set_permissions(&include, std::fs::Permissions::from_mode(0o000)).unwrap();
    let result = listing.provides(&include, OsStr::new("foo.h"));
    std::fs::set_permissions(&include, std::fs::Permissions::from_mode(0o755)).unwrap();
    let error = result.expect_err("permission denied is not an answer");
    assert!(error.to_string().contains("unreadable"), "{error:#}");
}

/// Only a GNU-dialect object compile whose depfile, if it asked for
/// one, lists every header may key from its read set.
#[test]
fn direct_keying_applies_to_gnu_object_compiles_with_complete_depfiles() {
    let parse = |argv: &[&str]| {
        CcArgs::parse(&argv.iter().map(|a| (*a).to_string()).collect::<Vec<_>>()).unwrap()
    };
    assert!(cc_direct_key_shape_ok(&parse(&[
        "cc", "-c", "a.c", "-o", "a.o"
    ])));
    assert!(cc_direct_key_shape_ok(&parse(&[
        "cc", "-MD", "-MF", "a.d", "-c", "a.c", "-o", "a.o"
    ])));
    assert!(
        !cc_direct_key_shape_ok(&parse(&["cc", "-MMD", "-c", "a.c", "-o", "a.o"])),
        "a user-header-only depfile is not the read set"
    );
    assert!(
        !cc_direct_key_shape_ok(&parse(&["cc", "-E", "a.c", "-o", "a.i"])),
        "only object compiles"
    );
    assert!(
        !cc_direct_key_shape_ok(&parse(&["clang-cl", "/c", "a.c", "/Foa.obj"])),
        "the private capture flags are GNU spellings"
    );
}

#[test]
fn direct_probe_material_separates_clients_paths_and_include_environment() {
    let root = tempfile::tempdir().unwrap();
    let compiler = root.path().join("compiler.exe");
    fs::write(&compiler, b"compiler image").unwrap();
    let variables = [
        ("PATH", root.path().join("first-bin").into_os_string()),
        ("CPATH", "first-include".into()),
    ];
    let client = |vars| {
        InvocationEnv::from_parts(
            vars,
            Some(root.path().to_owned()),
            None,
            root.path().to_owned(),
        )
    };
    let first = client(variables.clone().into_iter());
    let material =
        |env: &InvocationEnv| cc_direct_probe_material(compiler.to_str().unwrap(), env).unwrap();
    let expected = material(&first);
    for (name, value) in [
        ("PATH", root.path().join("second-bin").into_os_string()),
        ("CPATH", "second-include".into()),
    ] {
        let mut second = first.clone();
        second.set(name, value);
        assert_ne!(material(&second), expected, "{name}");
    }
    let mut unrelated = first.clone();
    unrelated.set("CLIENT_NOTE", "unrelated client value");
    assert_ne!(material(&unrelated), expected, "opaque drivers can read arbitrary variables");
    let mut internal = first.clone();
    internal.set("KACHE_LOG", "debug");
    assert_eq!(material(&internal), expected);
    let mut reversed_variables = variables;
    reversed_variables.reverse();
    let reversed = client(reversed_variables.into_iter());
    assert_eq!(material(&reversed), expected);
    assert_eq!(material(&first), expected);
}

/// The driver probe vouches for the capture flags once per binary: a
/// stand-in that ignores them fails it, and the answer is remembered.
#[cfg(unix)]
#[test]
fn the_direct_capture_probe_rejects_a_driver_that_writes_no_object_and_remembers() {
    let dir = tempfile::tempdir().unwrap();
    let memo = dir.path().join("probes");
    let script = |name: &str, body: &str| {
        let path = dir.path().join(name);
        kache_fs::testutil::write_executable(&path, body);
        path.to_str().unwrap().to_string()
    };
    let silent = script("silent-cc", "#!/bin/sh\nexit 0\n");
    assert!(!cc_driver_captures_dependencies(&silent, &memo));
    // Each half of the answer on its own is no answer: an object without
    // a usable depfile, a depfile without an object, or both with a
    // failing exit.
    let object_only = script(
        "object-only-cc",
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in -o) : > \"$2\"; shift;; esac; shift; done\n",
    );
    assert!(!cc_driver_captures_dependencies(&object_only, &memo));
    let depfile_only = script(
        "depfile-only-cc",
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in -MF) printf 'x: probe.c\\n' > \"$2\"; shift;; esac; shift; done\n",
    );
    assert!(!cc_driver_captures_dependencies(&depfile_only, &memo));
    let failing = script(
        "failing-cc",
        "#!/bin/sh\nout=; dep=\nwhile [ $# -gt 0 ]; do case \"$1\" in -o) out=$2; shift;; -MF) dep=$2; shift;; esac; shift; done\n: > \"$out\"\nprintf 'x: probe.c\\n' > \"$dep\"\nexit 1\n",
    );
    assert!(!cc_driver_captures_dependencies(&failing, &memo));
    let counting = script(
        "counting-cc",
        concat!(
            "#!/bin/sh\n",
            "echo run >> \"$(dirname \"$0\")/runs\"\n",
            "out=; dep=\n",
            "while [ $# -gt 0 ]; do case \"$1\" in -o) out=$2; shift;; -MF) dep=$2; shift;; esac; shift; done\n",
            ": > \"$out\"\n",
            "printf 'x: probe.c\\n' > \"$dep\"\n",
        ),
    );
    assert!(cc_driver_captures_dependencies(&counting, &memo));
    assert!(cc_driver_captures_dependencies(&counting, &memo));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("runs")).unwrap(),
        "run\n",
        "the second answer comes from the memo"
    );
    assert!(
        !cc_driver_captures_dependencies(&silent, &memo),
        "remembered as well"
    );
    assert!(
        !cc_driver_captures_dependencies(&dir.path().join("absent").to_string_lossy(), &memo),
        "an unresolvable driver is not probed"
    );
}

#[cfg(unix)]
#[test]
fn source_date_epoch_support_requires_successful_matching_expansions() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("unit.c"), "int x;\n").unwrap();
    fs::write(dir.path().join("kache.toml"), "").unwrap();
    let env = InvocationEnv::from_parts(
        [
            ("KACHE_CACHE_DIR", dir.path().join("cache").into_os_string()),
            (
                "KACHE_CONFIG",
                dir.path().join("kache.toml").into_os_string(),
            ),
            ("KACHE_HOST_CONFIG", "".into()),
        ],
        Some(dir.path().to_owned()),
        None,
        dir.path().to_owned(),
    );
    let parsed = |name: &str, body: &str| {
        let path = dir.path().join(name);
        kache_fs::testutil::write_executable(&path, body);
        CcArgs::parse_for(
            &[path.to_str().unwrap().into(), "-c".into(), "unit.c".into()],
            &env,
        )
        .unwrap()
    };
    let supported = parsed(
        "supported-cc",
        &format!(
            "#!/bin/sh\necho run >> '{}'\ntest \"$KACHE_CC_KEY_PROBE\" = 1 || exit 9\ntest \"$SOURCE_DATE_EPOCH\" = 946684800 || exit 8\nprintf '\"Jan  1 2000\" \"00:00:00\"\\n'\n",
            dir.path().join("runs").display(),
        ),
    );
    let memo_dir = crate::config::probe_memo_dir_for(&env).unwrap();
    let digest = cc_direct_probe_material(&supported.program, &env).unwrap();
    let current = crate::probe_memo::memo_path(&memo_dir, CC_SOURCE_DATE_EPOCH_PROBE_SCHEMA, "txt", &digest);
    for (schema, body) in [("cc-source-date-epoch-v1", "ok"), ("cc-source-date-epoch-v2", "all")] {
        let old = crate::probe_memo::memo_path(&memo_dir, schema, "txt", &digest);
        assert_ne!(current, old);
        crate::probe_memo::write_verified(&old, &digest, body);
        assert_eq!(crate::probe_memo::read_verified(&old, &digest).as_deref(), Some(body));
    }
    assert_eq!(cc_driver_source_date_epoch_support(&supported), CcSourceDateEpochSupport::DateTime);
    assert!(cc_driver_honors_source_date_epoch(&supported));
    assert!(cc_driver_honors_source_date_epoch(&supported));
    assert_eq!(
        fs::read_to_string(dir.path().join("runs")).unwrap(),
        "run\n"
    );
    for (name, body) in [
        ("empty-cc", "#!/bin/sh\nexit 0\n"),
        (
            "failed-cc",
            "#!/bin/sh\nprintf '\"Jan 1 2000\" \"00:00:00\"\\n'\nexit 1\n",
        ),
        (
            "wrong-date-cc",
            "#!/bin/sh\nprintf '\"Jan 2 2000\" \"00:00:00\"\\n'\n",
        ),
        (
            "wrong-time-cc",
            "#!/bin/sh\nprintf '\"Jan 1 2000\" \"00:00:01\"\\n'\n",
        ),
        ("signalled-cc", "#!/bin/sh\nkill -TERM $$\n"),
    ] {
        let args = parsed(name, body);
        for _ in 0..2 {
            assert!(!cc_driver_honors_source_date_epoch(&args), "{name}");
        }
    }
    let missing = CcArgs::parse_for(
        &[
            dir.path().join("absent-cc").to_str().unwrap().into(),
            "-c".into(),
            "unit.c".into(),
        ],
        &env,
    )
    .unwrap();
    assert!(!cc_driver_honors_source_date_epoch(&missing));
}

#[test]
fn direct_inputs_digest_follows_names_and_content_only() {
    let input = |name: &str, mapped: &str| crate::cache_key::CcPreprocessMemoInput {
        name: name.to_string(),
        mapped: mapped.to_string(),
        content: String::new(),
        fingerprint: crate::cache_key::FileFingerprint {
            path: format!("/x/{name}"),
            size: 1,
            mtime_ns: 2,
            ctime_ns: 3,
            inode: 4,
        },
        observed_ns: 0,
    };
    let base = cc_direct_inputs_digest(&[input("a.c", "1"), input("b.h", "2")]);
    assert_eq!(base.len(), 64);
    let mut moved = input("a.c", "1");
    moved.fingerprint.path = "/elsewhere/a.c".to_string();
    moved.fingerprint.mtime_ns = 99;
    moved.content = "raw bytes that spell this checkout's root".to_string();
    assert_eq!(
        cc_direct_inputs_digest(&[moved, input("b.h", "2")]),
        base,
        "local paths, timestamps and unmapped project bytes do not change the digest"
    );
    assert_eq!(
        cc_direct_inputs_digest(&[input("b.h", "2"), input("a.c", "1")]),
        base,
        "listing order does not either; the source text carries include order"
    );
    assert_ne!(
        cc_direct_inputs_digest(&[input("a.c", "1"), input("b.h", "3")]),
        base
    );
    assert_eq!(
        cc_direct_inputs_digest(&[input("a.c", "1"), input("b.h", "2"), input("a.c", "1")]),
        base,
        "repeated identical dependencies do not change the read set"
    );
    assert_ne!(cc_direct_inputs_digest(&[input("a.c", "1")]), base);
    assert_ne!(
        cc_direct_inputs_digest(&[input("a.c", "2"), input("b.h", "1")]),
        base,
        "exchanging contents between mapped names changes the read set"
    );
    assert_ne!(
        cc_direct_inputs_digest(&[input("renamed.c", "1"), input("b.h", "2")]),
        base,
        "a changed mapped name is a different input"
    );
    // A toolchain header counts by its raw bytes: a checkout root that
    // happens to appear in its text is not this checkout's business.
    let mut system = input("/usr/include/stdio.h", "mapped-under-tmp-root");
    system.fingerprint.path = "/usr/include/stdio.h".to_string();
    system.content = "raw".to_string();
    let mut elsewhere = system.clone();
    elsewhere.mapped = "mapped-without-that-root".to_string();
    assert_eq!(
        cc_direct_inputs_digest(std::slice::from_ref(&system)),
        cc_direct_inputs_digest(std::slice::from_ref(&elsewhere))
    );
}

#[test]
fn a_read_set_with_an_assembler_include_is_not_keyable() {
    let dir = tempfile::tempdir().unwrap();
    let plain = dir.path().join("plain.h");
    let sneaky = dir.path().join("sneaky.h");
    let libc = dir.path().join("cdefs.h");
    std::fs::write(&plain, "#define X 1\n").unwrap();
    std::fs::write(&sneaky, "__asm__(\".incbin \\\"blob.bin\\\"\");\n").unwrap();
    // The shape of glibc's `<sys/cdefs.h>`: an asm operand built from
    // macros is a definition, not a file the assembler reads.
    std::fs::write(
        &libc,
        "#define __ASMNAME(cname) __asm__ (__ASMNAME2 (__USER_LABEL_PREFIX__, cname))\n\
             #define __ASMNAME2(prefix, cname) __STRING (prefix) cname\n",
    )
    .unwrap();
    assert_eq!(
        cc_inputs_hide_assembler_input(std::slice::from_ref(&plain)),
        None
    );
    assert_eq!(
        cc_inputs_hide_assembler_input(std::slice::from_ref(&libc)),
        None,
        "macro-built asm operands are the libc norm"
    );
    let pasted = dir.path().join("pasted.h");
    std::fs::write(
        &pasted,
        "#define EMBED(name) __asm__(\".incbin \\\"\" #name \"\\\"\")\n",
    )
    .unwrap();
    assert_eq!(
        cc_inputs_hide_assembler_input(std::slice::from_ref(&pasted)),
        Some(".incbin"),
        "a stringised operand still spells the directive"
    );
    assert_eq!(
        cc_inputs_hide_assembler_input(&[plain, sneaky]),
        Some(".incbin")
    );
    assert_eq!(
        cc_inputs_hide_assembler_input(&[dir.path().join("absent.h")]),
        None,
        "an unreadable input is the fingerprinting step's problem"
    );
}

/// A captured read set that hides a file from the assembler is not keyed,
/// and the debug log names the construct that hides it.
#[test]
fn a_captured_read_set_that_hides_an_assembler_input_names_the_construct() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("unit.c");
    let header = dir.path().join("embed.h");
    std::fs::write(&source, "#include \"embed.h\"\n").unwrap();
    std::fs::write(&header, "__asm__(\".incbin \\\"blob.bin\\\"\");\n").unwrap();
    let depfile = dir.path().join("unit.d");
    let make = |path: &Path| path.to_string_lossy().replace(' ', "\\ ");
    std::fs::write(
        &depfile,
        format!("unit.o: {} {}\n", make(&source), make(&header)),
    )
    .unwrap();
    let source = source.to_string_lossy().into_owned();
    let parsed = CcArgs::parse(&s(&["cc", "-c", &source])).unwrap();
    let file_hasher = crate::cache_key::FileHasher::new();
    let capture = kache_log::capture();
    let inputs = CcCompiler::new().captured_inputs(&parsed, &depfile, &file_hasher);
    assert!(inputs.is_none());
    let log = capture.records().join("\n");
    assert!(
        log.contains(
            "unit.c not keyed from its read set: \
             the assembler may read a file the key cannot see (`.incbin`)"
        ),
        "{log}"
    );
}

/// Two build directories spell `OUT_DIR` differently; after the map they
/// agree on the generated-header include, so their read-set memos meet.
#[test]
fn out_dir_maps_make_generated_includes_portable_across_build_directories() {
    let cwd = Path::new("/registry/src/index/libfoo-sys-1.0.0");
    let maps_for = |target: &str| {
        let mut maps = vec![CcPrefixMap {
            from: cwd.to_string_lossy().to_string(),
            to: CC_ROOT_SENTINEL.to_string(),
        }];
        let out = format!("{target}/debug/build/libfoo-sys-abc123/out");
        push_cargo_out_dir_maps(&mut maps, cwd, Path::new(&out));
        maps.sort_by_key(|m| std::cmp::Reverse(m.from.len()));
        maps
    };
    let a = maps_for("/work/job-a/target");
    let b = maps_for("/work/job-b/target");
    let include_a = "-I/work/job-a/target/debug/build/libfoo-sys-abc123/out/include";
    let include_b = "-I/work/job-b/target/debug/build/libfoo-sys-abc123/out/include";
    let mapped_a = apply_cc_prefix_maps_to_bytes(include_a.as_bytes().to_vec(), &a);
    let mapped_b = apply_cc_prefix_maps_to_bytes(include_b.as_bytes().to_vec(), &b);
    assert_eq!(mapped_a, mapped_b);
    assert_eq!(
        String::from_utf8(mapped_a).unwrap(),
        format!("-I{CC_OUT_DIR_SENTINEL}/include"),
        "OUT_DIR wins over the target directory it sits in"
    );
    let sibling = "-I/work/job-a/target/debug/build/libz-sys-def456/out/include";
    assert_eq!(
        String::from_utf8(apply_cc_prefix_maps_to_bytes(
            sibling.as_bytes().to_vec(),
            &a
        ))
        .unwrap(),
        format!("-I{CC_TARGET_SENTINEL}/debug/build/libz-sys-def456/out/include"),
        "a dependency's OUT_DIR under the same target directory maps too"
    );
    assert_eq!(
        cc_unmapped_path_candidates(&format!("{CC_OUT_DIR_SENTINEL}/include/x.h"), &b),
        vec![PathBuf::from(
            "/work/job-b/target/debug/build/libfoo-sys-abc123/out/include/x.h"
        )],
        "a recorded name resolves to this build directory's file"
    );
}

/// The map-set key follows the pairs, not their order or duplicates, and
/// changes with either side of any pair.
#[test]
fn prefix_maps_key_follows_the_pairs_only() {
    let map = |from: &str, to: &str| CcPrefixMap {
        from: from.to_string(),
        to: to.to_string(),
    };
    let a = cc_prefix_maps_key(&[
        map("/w/a", "/kache/root"),
        map("/w/a/target", "/kache/cc-target"),
    ]);
    let reordered = cc_prefix_maps_key(&[
        map("/w/a/target", "/kache/cc-target"),
        map("/w/a", "/kache/root"),
    ]);
    let duplicated = cc_prefix_maps_key(&[
        map("/w/a", "/kache/root"),
        map("/w/a", "/kache/root"),
        map("/w/a/target", "/kache/cc-target"),
    ]);
    assert_eq!(a, reordered);
    assert_eq!(a, duplicated);
    assert_ne!(
        a,
        cc_prefix_maps_key(&[
            map("/w/b", "/kache/root"),
            map("/w/a/target", "/kache/cc-target")
        ])
    );
    assert_ne!(
        a,
        cc_prefix_maps_key(&[
            map("/w/a", "/kache/other"),
            map("/w/a/target", "/kache/cc-target")
        ])
    );
    assert_ne!(a, cc_prefix_maps_key(&[map("/w/a", "/kache/root")]));
    assert_eq!(
        cc_prefix_maps_key(&[map("", "/kache/root")]),
        cc_prefix_maps_key(&[]),
        "an empty source maps nothing and does not key"
    );
}

/// From Cargo 1.100 a build script's OUT_DIR is `build/<pkg>/<hash>/out`.
/// The compile still maps its own OUT_DIR and the target directory, and a
/// dependency's include maps to the name it has in the legacy layout.
#[test]
fn per_unit_out_dirs_map_like_the_legacy_layout() {
    let _lock = crate::test_support::process_state_test_lock();
    // SAFETY: the process-state lock serialises environment edits.
    unsafe { std::env::remove_var("TARGET") };
    let cwd = Path::new("/registry/src/index/libfoo-sys-1.0.0");
    let target = "/work/new/target";
    let out = PathBuf::from(format!(
        "{target}/debug/build/libfoo-sys/0123456789abcdef/out"
    ));
    let dep = format!("{target}/debug/build/libz-sys/fedcba9876543210/out/include");
    let mut maps = Vec::new();
    push_cargo_out_dir_maps(&mut maps, cwd, &out);
    push_cargo_dep_out_dir_maps(&mut maps, cwd, &out, &[PathBuf::from(&dep)]);
    maps.sort_by_key(|m| std::cmp::Reverse(m.from.len()));
    let mapped = |arg: &str| {
        String::from_utf8(apply_cc_prefix_maps_to_bytes(
            arg.as_bytes().to_vec(),
            &maps,
        ))
        .unwrap()
    };
    assert_eq!(
        mapped(&format!("-I{dep}")),
        format!("-I{CC_DEP_OUT_DIR_SENTINEL}/libz-sys/include")
    );
    assert_eq!(
        mapped(&format!("{}/gen.h", out.display())),
        format!("{CC_OUT_DIR_SENTINEL}/gen.h")
    );
    assert_eq!(
        mapped(&format!("{target}/debug/libother.a")),
        format!("{CC_TARGET_SENTINEL}/debug/libother.a")
    );
}

/// `cargo check` and `cargo test` give a dependency's OUT_DIR different
/// metadata hashes. Named by crate, the include maps the same in both
/// jobs and resolves back to each job's own directory, so the two share
/// one memo; the compile's own OUT_DIR keeps its map; anything that is
/// not a `build/<name>-<hash>/out` directory, and two units of one crate
/// name, keep the target-directory map with the hash in it.
#[test]
fn dependency_out_dir_maps_drop_the_metadata_hash() {
    let _lock = crate::test_support::process_state_test_lock();
    let cwd = Path::new("/registry/src/index/libfoo-sys-1.0.0");
    let maps_for = |target: &str, includes: &[&str]| {
        let mut maps = vec![CcPrefixMap {
            from: cwd.to_string_lossy().to_string(),
            to: CC_ROOT_SENTINEL.to_string(),
        }];
        let out = PathBuf::from(format!("{target}/debug/build/libfoo-sys-abc123/out"));
        let includes: Vec<PathBuf> = includes.iter().map(PathBuf::from).collect();
        push_cargo_out_dir_maps(&mut maps, cwd, &out);
        push_cargo_dep_out_dir_maps(&mut maps, cwd, &out, &includes);
        maps.sort_by_key(|m| std::cmp::Reverse(m.from.len()));
        maps
    };
    let mapped = |maps: &[CcPrefixMap], arg: &str| {
        String::from_utf8(apply_cc_prefix_maps_to_bytes(arg.as_bytes().to_vec(), maps)).unwrap()
    };
    let no_dep_map = |maps: &[CcPrefixMap]| {
        maps.iter()
            .all(|m| !m.to.starts_with(CC_DEP_OUT_DIR_SENTINEL))
    };
    let check_z = "/work/check/target/debug/build/libz-sys-0123456789abcdef/out/include";
    let test_z = "/work/test/target/debug/build/libz-sys-fedcba9876543210/out/include";
    let own = "/work/check/target/debug/build/libfoo-sys-abc123/out/include";
    let check = maps_for("/work/check/target", &[check_z, own]);
    let test = maps_for("/work/test/target", &[test_z]);
    let shared = format!("-I{CC_DEP_OUT_DIR_SENTINEL}/libz-sys/include");
    assert_eq!(mapped(&check, &format!("-I{check_z}")), shared);
    assert_eq!(mapped(&test, &format!("-I{test_z}")), shared);
    assert_eq!(
        mapped(&check, &format!("-I{own}")),
        format!("-I{CC_OUT_DIR_SENTINEL}/include"),
        "the compile's own OUT_DIR keeps its map"
    );
    assert_eq!(
        cc_unmapped_path_candidates(
            &format!("{CC_DEP_OUT_DIR_SENTINEL}/libz-sys/include/zlib.h"),
            &test
        ),
        vec![PathBuf::from(format!("{test_z}/zlib.h"))],
        "a recorded name resolves to this job's copy"
    );
    assert!(
        mapped(
            &check,
            "/work/check/target/debug/build/libz-sys-0123456789abcdef/out/zconf.h"
        )
        .starts_with(CC_DEP_OUT_DIR_SENTINEL),
        "the whole unit `out` directory maps, not only the include directory"
    );

    // The same memo, then: `-I` differs only by the hash.
    let compiler = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let memo = |maps: &[CcPrefixMap], include: &str| {
        let parsed = CcArgs::parse(&[
            compiler.clone(),
            "-c".to_string(),
            "memo-source.c".to_string(),
            format!("-I{include}"),
        ])
        .unwrap();
        cc_preprocess_memo_key(&parsed, maps, "test compiler version").unwrap()
    };
    assert_eq!(memo(&check, check_z), memo(&test, test_z));
    assert_ne!(
        memo(&check, check_z),
        memo(&check, "/elsewhere/include"),
        "an include directory outside the maps still keys"
    );

    for (why, includes) in [
        (
            "a directory beside `build`",
            vec!["/work/check/target/debug/deps/include"],
        ),
        (
            "a unit without `out`",
            vec!["/work/check/target/debug/build/libz-sys-0123456789abcdef/include"],
        ),
        (
            "a short hash",
            vec!["/work/check/target/debug/build/libz-sys-1/out/include"],
        ),
        (
            "a non-hex hash",
            vec!["/work/check/target/debug/build/libz-sys-0123456789abcdeg/out/include"],
        ),
        (
            "no crate name",
            vec!["/work/check/target/debug/build/-0123456789abcdef/out/include"],
        ),
        (
            "`build` directly under the target",
            vec!["/work/check/target/build/libz-sys-0123456789abcdef/out/include"],
        ),
        (
            "`build` too deep",
            vec!["/work/check/target/a/b/c/build/libz-sys-0123456789abcdef/out/include"],
        ),
        (
            "a directory outside the target",
            vec!["/work/other/target/debug/build/libz-sys-0123456789abcdef/out/include"],
        ),
        (
            "two units of one crate",
            vec![
                check_z,
                "/work/check/target/debug/build/libz-sys-fedcba9876543210/out/include",
            ],
        ),
    ] {
        let maps = maps_for("/work/check/target", &includes);
        assert!(no_dep_map(&maps), "{why}: {maps:?}");
    }
    let two = maps_for(
        "/work/check/target",
        &[
            check_z,
            "/work/check/target/debug/build/libz-sys-fedcba9876543210/out/include",
        ],
    );
    assert_eq!(
        mapped(&two, &format!("-I{check_z}")),
        format!("-I{CC_TARGET_SENTINEL}/debug/build/libz-sys-0123456789abcdef/out/include"),
        "two units of one crate keep the hash"
    );
    // A target triple between the target directory and the profile.
    let cross = maps_for(
        "/work/check/target/aarch64-unknown-linux-gnu",
        &[
            "/work/check/target/aarch64-unknown-linux-gnu/debug/build/libz-sys-0123456789abcdef/out/include",
        ],
    );
    assert_eq!(
        mapped(
            &cross,
            "-I/work/check/target/aarch64-unknown-linux-gnu/debug/build/libz-sys-0123456789abcdef/out/include"
        ),
        shared
    );
    // One map per root: pushing the same include twice adds nothing.
    let twice = maps_for("/work/check/target", &[check_z, check_z]);
    assert_eq!(
        twice
            .iter()
            .filter(|m| m.to.starts_with(CC_DEP_OUT_DIR_SENTINEL))
            .count(),
        1
    );
    // The map ends at `out` however deep the include directory sits
    // below it, and when the include directory is `out` itself.
    let deep = "/work/check/target/debug/build/libz-sys-0123456789abcdef/out/include/git2";
    let at_out = "/work/check/target/debug/build/libz-sys-0123456789abcdef/out";
    for dir in [deep, at_out] {
        let maps = maps_for("/work/check/target", &[dir]);
        assert_eq!(
            mapped(&maps, &format!("-I{deep}")),
            format!("-I{CC_DEP_OUT_DIR_SENTINEL}/libz-sys/include/git2"),
            "include directory {dir}"
        );
        assert_eq!(
            mapped(&maps, &format!("-I{at_out}")),
            format!("-I{CC_DEP_OUT_DIR_SENTINEL}/libz-sys"),
            "include directory {dir}"
        );
    }
}

/// A keyed variable can name a directory under this build's target; mapped,
/// two build directories share the memo, unmapped they do not.
#[test]
fn memo_key_maps_environment_values_like_arguments() {
    let compiler = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let parsed = CcArgs::parse(&[compiler, "-c".to_string(), "memo-source.c".to_string()]).unwrap();
    let maps_for = |job: &str| {
        vec![CcPrefixMap {
            from: format!("/work/{job}/target"),
            to: CC_TARGET_SENTINEL.to_string(),
        }]
    };
    let key = |job: &str| {
        let mut invocation = parsed.clone();
        invocation.invocation_env.set(
            "CPATH",
            format!("/work/{job}/target/debug/build/kt-sys-1/out/include"),
        );
        cc_preprocess_memo_key(&invocation, &maps_for(job), "test compiler version").unwrap()
    };
    let a = key("job-a");
    let b = key("job-b");
    assert_eq!(
        a, b,
        "the mapped value is the same in both build directories"
    );
    let mut elsewhere_invocation = parsed.clone();
    elsewhere_invocation
        .invocation_env
        .set("CPATH", "/elsewhere/include");
    let elsewhere = cc_preprocess_memo_key(
        &elsewhere_invocation,
        &maps_for("job-a"),
        "test compiler version",
    )
    .unwrap();
    assert_ne!(
        elsewhere, a,
        "an include directory outside the maps still keys"
    );
}

/// The env-reading wrapper: an empty OUT_DIR or SDKROOT is unset, the
/// OUT_DIR maps ride only on an enabled normalizer, and pushing the same
/// roots twice leaves one map per root.
#[test]
fn out_dir_and_sdk_maps_follow_the_environment_and_the_normalize_switch() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("target/debug/build/pkg-1/out");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(dir.path().join("a.c"), "int a;\n").unwrap();
    let env = InvocationEnv::from_parts(
        [
            ("OUT_DIR", out.as_os_str().to_owned()),
            ("SDKROOT", "".into()),
            ("KACHE_BASE_DIR", "".into()),
        ],
        Some(dir.path().to_path_buf()),
        None,
        dir.path().to_path_buf(),
    );
    let mut parsed = CcArgs::parse_for(&s(&["cc", "-c", "a.c", "-o", "a.o"]), &env).unwrap();
    let has = |maps: &[CcPrefixMap], to: &str| maps.iter().any(|m| m.to == to);
    let maps = cc_prefix_maps(&parsed, &[]);
    assert!(has(&maps, CC_OUT_DIR_SENTINEL), "{maps:?}");
    assert!(has(&maps, CC_TARGET_SENTINEL), "{maps:?}");
    assert!(
        !has(&maps, CC_BASE_SENTINEL),
        "an empty base directory is unset"
    );
    assert!(
        !has(&maps, CC_SDKROOT_SENTINEL),
        "an empty SDKROOT is unset"
    );
    let base = dir.path().join("explicit-base");
    parsed.invocation_env.set("KACHE_BASE_DIR", &base);
    let with_base = cc_prefix_maps(&parsed, &[]);
    assert!(
        with_base
            .iter()
            .any(|map| Path::new(&map.from) == base && map.to == "/kache/base-dir"),
        "the client-supplied base must retain its own map: {with_base:?}",
    );
    parsed.invocation_env.set("KACHE_BASE_DIR", "");

    let dep_include = dir
        .path()
        .join("target/debug/build/libz-sys-0123456789abcdef/out/include");
    std::fs::create_dir_all(&dep_include).unwrap();
    for include_args in [
        s(&["-isystem", dep_include.to_str().unwrap()]),
        vec![format!("-isystem{}", dep_include.display())],
    ] {
        let mut with_include = parsed.clone();
        with_include.rest.extend(include_args);
        let dep_maps = cc_prefix_maps(&with_include, &[]);
        let joined = format!("-isystem{}", dep_include.display());
        assert_eq!(
            apply_cc_prefix_maps_to_bytes(joined.into_bytes(), &dep_maps),
            format!("-isystem{CC_DEP_OUT_DIR_SENTINEL}/libz-sys/include").into_bytes(),
            "system include directories must discover the dependency OUT_DIR map"
        );
    }

    let froms: std::collections::HashSet<&str> = maps.iter().map(|m| m.from.as_str()).collect();
    assert_eq!(froms.len(), maps.len(), "one map per root: {maps:?}");

    parsed.invocation_env.set("SDKROOT", dir.path().join("sdk"));
    assert!(has(&cc_prefix_maps(&parsed, &[]), CC_SDKROOT_SENTINEL));

    parsed.invocation_env.set("OUT_DIR", "");
    let maps = cc_prefix_maps(&parsed, &[]);
    assert!(
        !has(&maps, CC_OUT_DIR_SENTINEL),
        "an empty OUT_DIR is unset"
    );
    assert!(!has(&maps, CC_TARGET_SENTINEL));

    parsed.invocation_env.set("OUT_DIR", out.as_os_str());
    parsed.invocation_env.set("KACHE_CC_PATH_NORMALIZE", "0");
    assert!(
        cc_prefix_maps(&parsed, &[]).is_empty(),
        "no maps at all when normalization is off, OUT_DIR included"
    );

    let mut twice = Vec::new();
    push_cargo_out_dir_maps(&mut twice, dir.path(), &out);
    let once = twice.len();
    push_cargo_out_dir_maps(&mut twice, dir.path(), &out);
    assert_eq!(
        twice.len(),
        once,
        "roots already mapped are not pushed again"
    );
    let twice_froms: std::collections::HashSet<&str> =
        twice.iter().map(|m| m.from.as_str()).collect();
    assert_eq!(
        twice_froms.len(),
        once,
        "no root is mapped twice: {twice:?}"
    );
    assert!(
        (2..=4).contains(&once),
        "each root once per spelling, canonical or not: {twice:?}"
    );
}

/// The per-process memo of the prefix maps answers only for the same
/// configured base dirs: a change there recomputes them.
#[test]
fn remembered_prefix_maps_follow_the_configured_base_dirs() {
    let mut lock = crate::test_support::process_state_test_lock();
    let dir = lock.enter();
    std::fs::write(dir.as_path().join("a.c"), "int a;\n").unwrap();
    let saved: Vec<(&str, Option<std::ffi::OsString>)> = [
        "OUT_DIR",
        "SDKROOT",
        "KACHE_CC_PATH_NORMALIZE",
        "KACHE_BASE_DIR",
    ]
    .into_iter()
    .map(|name| (name, std::env::var_os(name)))
    .collect();
    // SAFETY: the process-state lock serialises environment edits.
    unsafe {
        for (name, _) in &saved {
            std::env::remove_var(name);
        }
    }
    let parsed = CcArgs::parse(&s(&["cc", "-c", "a.c", "-o", "a.o"])).unwrap();
    let base = vec![
        std::env::current_dir()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
    ];
    let is_base = |maps: &[CcPrefixMap]| {
        maps.iter()
            .any(|m| m.to == crate::path_normalizer::configured_base_dir_target(0))
    };

    assert!(!is_base(&cc_prefix_maps(&parsed, &[])));
    let with_base = cc_prefix_maps(&parsed, &base);
    assert!(is_base(&with_base), "{with_base:?}");
    assert_eq!(with_base, cc_prefix_maps_uncached(&parsed, &base));
    assert_eq!(cc_prefix_maps(&parsed, &base), with_base);

    unsafe {
        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

/// Only a memo captured from the compile's own read set goes to the
/// daemon; one from a preceding expansion stays on the revalidating path,
/// and so does one with a stamp observed before it settled.
#[test]
fn only_a_captured_memo_is_handed_to_the_daemon_and_discarding_forgets_it() {
    let input = crate::cache_key::CcPreprocessMemoInput {
        name: "a.h".to_string(),
        mapped: "m".repeat(64),
        content: "c".repeat(64),
        fingerprint: crate::cache_key::FileFingerprint {
            path: "/x/a.h".to_string(),
            size: 1,
            mtime_ns: 2,
            ctime_ns: 3,
            inode: 4,
        },
        observed_ns: 3 + crate::cache_key::HASH_SETTLE_NS,
    };
    let pending = |captured| PendingCcPreprocessMemo {
        memo_key: "k".repeat(64),
        preprocessed_hash: "p".repeat(64),
        fingerprints: vec![input.clone()],
        prefix_maps: Vec::new(),
        captured,
    };
    let compiler = CcCompiler::new();
    assert!(compiler.captured_preprocess_memo().is_none());

    compiler
        .pending_preprocess_memo
        .replace(Some(pending(false)));
    assert!(compiler.captured_preprocess_memo().is_none());

    compiler
        .pending_preprocess_memo
        .replace(Some(pending(true)));
    let memo = compiler.captured_preprocess_memo().unwrap();
    assert_eq!(memo.memo_key, "k".repeat(64));
    assert_eq!(memo.preprocessed_hash, "p".repeat(64));
    assert_eq!(
        memo.inputs,
        vec![crate::daemon_publish::memo_input_for_wire(&input)]
    );
    // Handing it over leaves it pending until the daemon has taken it.
    assert!(compiler.pending_preprocess_memo.borrow().is_some());

    // A daemon from an older release would record any stamp it is given.
    let mut unsettled = input.clone();
    unsettled.name = "b.h".to_string();
    unsettled.observed_ns -= 1;
    compiler
        .pending_preprocess_memo
        .replace(Some(PendingCcPreprocessMemo {
            fingerprints: vec![input.clone(), unsettled],
            ..pending(true)
        }));
    assert!(compiler.captured_preprocess_memo().is_none());
    assert!(
        compiler.pending_preprocess_memo.borrow().is_some(),
        "the wrapper records it itself"
    );

    compiler.discard_preprocess_memo();
    assert!(compiler.pending_preprocess_memo.borrow().is_none());
}

/// A memo identity spelled in mapped or toolchain paths is shared by
/// every checkout; one that spells a raw checkout root is not.
#[test]
fn a_memo_identity_is_portable_only_when_every_root_is_mapped() {
    let parse = |argv: &[&str]| {
        CcArgs::parse(&argv.iter().map(|a| (*a).to_string()).collect::<Vec<_>>()).unwrap()
    };
    let maps = vec![CcPrefixMap {
        from: "/work/checkout".to_string(),
        to: CC_ROOT_SENTINEL.to_string(),
    }];
    let cwd = Path::new("/work/checkout/build");
    assert!(cc_memo_identity_portable(
        &parse(&[
            "cc",
            "-I/work/checkout/include",
            "-I/usr/include/foo",
            "-c",
            "../src/a.c"
        ]),
        cwd,
        &maps
    ));
    assert!(
        !cc_memo_identity_portable(&parse(&["cc", "-c", "a.c"]), Path::new("/tmp/build"), &maps),
        "an unmapped working directory"
    );
    assert!(
        !cc_memo_identity_portable(&parse(&["cc", "-c", "/tmp/elsewhere/a.c"]), cwd, &maps),
        "an unmapped source"
    );
    assert!(
        !cc_memo_identity_portable(&parse(&["cc", "-I/tmp/gen", "-c", "a.c"]), cwd, &maps),
        "an unmapped include directory"
    );
    assert!(
        !cc_memo_identity_portable(&parse(&["cc", "-c", "a.c"]), cwd, &[]),
        "no maps at all"
    );
    let catch_all = vec![
        CcPrefixMap {
            from: "/tmp/oot-build".to_string(),
            to: CC_BUILD_SENTINEL.to_string(),
        },
        CcPrefixMap {
            from: "/tmp/checkout".to_string(),
            to: CC_BASE_SENTINEL.to_string(),
        },
    ];
    assert!(
        !cc_memo_identity_portable(
            &parse(&["cc", "-c", "/tmp/checkout/src/a.c"]),
            Path::new("/tmp/oot-build"),
            &catch_all
        ),
        "a working directory the catch-all sentinel stands for is this checkout's"
    );
}

#[test]
fn source_date_epoch_support_distinguishes_timestamp_pinning() {
    assert_eq!(cc_source_date_epoch_support(b"\"Jan  1 2000\" \"00:00:00\"\n\"Sat Jan  1 00:00:00 2000\"\n"), CcSourceDateEpochSupport::All);
    assert_eq!(cc_source_date_epoch_support(b"\"Jan  1 2000\" \"00:00:00\"\n\"Mon Jan  1 00:00:00 2001\"\n"), CcSourceDateEpochSupport::DateTime);
    assert_eq!(cc_source_date_epoch_support(b""), CcSourceDateEpochSupport::None);
    assert_eq!(cc_source_date_epoch_support(b"compiler error"), CcSourceDateEpochSupport::None);
}

#[test]
fn a_memo_hash_carries_the_path_bound_flag() {
    let digest = "a".repeat(64);
    for path_bound in [false, true] {
        for timestamp_sensitive in [false, true] {
            let encoded = cc_memo_hash(&digest, path_bound, timestamp_sensitive);
            assert_eq!(cc_memo_hash_parts(&encoded), (digest.as_str(), path_bound, timestamp_sensitive));
        }
    }
    assert_eq!(cc_memo_hash(&digest, false, false), digest);
    assert_eq!(cc_memo_hash(&digest, true, false), format!("pb:{digest}"));
    assert_eq!(cc_memo_hash(&digest, true, true), format!("ts:pb:{digest}"));
    assert_eq!(cc_memo_hash_parts(""), ("", false, false));
    assert_eq!(cc_memo_hash_parts("unknown:hash"), ("unknown:hash", false, false));
}

/// The memo identity folds the mapping targets as a set: two checkouts
/// whose roots sort differently by length still agree.
#[test]
fn memo_key_ignores_the_order_of_the_prefix_maps() {
    let _lock = crate::test_support::process_state_test_lock();
    let compiler = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let parsed = CcArgs::parse(&[compiler, "-c".to_string(), "memo-source.c".to_string()]).unwrap();
    let map = |from: &str, to: &str| CcPrefixMap {
        from: from.to_string(),
        to: to.to_string(),
    };
    let short_base = vec![
        map("/work/a/oot-build", CC_BUILD_SENTINEL),
        map("/work/a/src", CC_BASE_SENTINEL),
    ];
    let long_base = vec![
        map("/tmp/.tmpEQwlo9-long", CC_BASE_SENTINEL),
        map("/tmp/oot-build", CC_BUILD_SENTINEL),
    ];
    assert_eq!(
        cc_preprocess_memo_key(&parsed, &short_base, "v").unwrap(),
        cc_preprocess_memo_key(&parsed, &long_base, "v").unwrap()
    );
    let other_targets = vec![map("/work/a/oot-build", CC_BUILD_SENTINEL)];
    assert_ne!(
        cc_preprocess_memo_key(&parsed, &short_base, "v").unwrap(),
        cc_preprocess_memo_key(&parsed, &other_targets, "v").unwrap(),
        "a different set of targets is a different mapping"
    );
}

#[test]
fn clang_cl_separate_value_is_not_read_as_a_flag() {
    // cargo-xwin passes include dirs as `-I <dir>` with absolute Unix paths.
    // Under clang-cl a leading `/` spells a flag, but the token is `-I`'s
    // value and the compile is cacheable.
    for argv in [
        &[
            "clang-cl",
            "-c",
            "-I",
            "/abs/include",
            "/Fofoo.obj",
            "foo.c",
        ][..],
        &["clang-cl", "-c", "foo.c", "-o", "/abs/out/foo.obj"][..],
        &["gcc", "-c", "-I", "/abs/include", "-o", "foo.o", "foo.c"][..],
    ] {
        let parsed = CcArgs::parse(&s(argv)).unwrap();
        let reasons = parsed.refuse_reasons(&[]);
        assert!(reasons.is_empty(), "{argv:?}: {reasons:?}");
    }
    let parsed = CcArgs::parse(&s(&[
        "clang-cl",
        "-c",
        "-I",
        "/abs/include",
        "/Fofoo.obj",
        "foo.c",
    ]))
    .unwrap();
    assert_eq!(parsed.includes, vec![PathBuf::from("/abs/include")]);
}

#[test]
fn clang_cl_flag_after_a_separate_value_is_still_classified() {
    // Only the one value token is skipped: an unmodeled flag right after it,
    // or after a flag that takes no value, still refuses the compile.
    for (argv, flag) in [
        (
            &[
                "clang-cl",
                "-c",
                "-I",
                "/abs/include",
                "/kache-unknown",
                "foo.c",
            ][..],
            "/kache-unknown",
        ),
        (
            &["clang-cl", "-c", "/kache-unknown", "foo.c"][..],
            "/kache-unknown",
        ),
    ] {
        let parsed = CcArgs::parse(&s(argv)).unwrap();
        let reasons = format!("{:?}", parsed.refuse_reasons(&[]));
        assert!(reasons.contains(flag), "{argv:?}: {reasons}");
    }
}

/// The compile cargo-xwin's `CFLAGS_x86_64_pc_windows_msvc` produces through
/// the `cc` crate (libwebp-sys, cross-compiled from Linux).
fn cargo_xwin_clang_cl_argv() -> Vec<String> {
    s(&[
        "clang-cl",
        "-nologo",
        "-MT",
        "-O2",
        "-Brepro",
        "--target=x86_64-pc-windows-msvc",
        "-I",
        "/home/u/.cargo/registry/src/libwebp-sys-0.9.6/vendor",
        "-D_CRT_SECURE_NO_WARNINGS",
        "-msse4.1",
        "-DNDEBUG=1",
        "--target=x86_64-pc-windows-msvc",
        "-Wno-unused-command-line-argument",
        "-fuse-ld=lld-link",
        "/imsvc",
        "/home/u/.cache/cargo-xwin/xwin/crt/include",
        "/imsvc",
        "/home/u/.cache/cargo-xwin/xwin/sdk/include/ucrt",
        "-Fo/home/u/target/out/ba9ae331e1c03d63-sharpyuv_cpu.o",
        "-c",
        "--",
        "/home/u/.cargo/registry/src/libwebp-sys-0.9.6/vendor/sharpyuv/sharpyuv_cpu.c",
    ])
}

#[test]
fn cargo_xwin_clang_cl_compile_is_cacheable() {
    let parsed = CcArgs::parse(&cargo_xwin_clang_cl_argv()).unwrap();
    let reasons = parsed.refuse_reasons(&[]);
    assert!(reasons.is_empty(), "{reasons:?}");
    assert_eq!(parsed.sources.len(), 1);
}

#[test]
fn clang_cl_system_include_and_linker_selection_rows() {
    use crate::compiler::flags::{Dialect, FlagClass};
    for flag in [
        "/imsvc",
        "-imsvc",
        "/imsvcC:\\sdk\\include",
        "-imsvc/sdk/include",
    ] {
        assert_eq!(
            classify_cc_flag(flag, Dialect::Cl),
            Some(FlagClass::PreprocessorCaptured),
            "{flag}"
        );
    }
    // `-imsvc` is a clang-cl spelling only.
    assert_eq!(classify_cc_flag("-imsvc", Dialect::Gnu), None);
    for dialect in [Dialect::Gnu, Dialect::Cl] {
        assert_eq!(
            classify_cc_flag("-fuse-ld=lld-link", dialect),
            Some(FlagClass::RawKeyed)
        );
    }
    // The joined spelling is one token; nothing after it is consumed.
    let parsed = CcArgs::parse(&s(&[
        "clang-cl",
        "-c",
        "/imsvcC:\\sdk",
        "/kache-unknown",
        "foo.c",
    ]))
    .unwrap();
    assert!(format!("{:?}", parsed.refuse_reasons(&[])).contains("/kache-unknown"));
}

#[test]
fn clang_cl_system_include_dirs_stay_in_the_preprocessor_expansion() {
    // The SDK headers must reach the key: `/EP` keeps `/imsvc <dir>`.
    let parsed = CcArgs::parse(&cargo_xwin_clang_cl_argv()).unwrap();
    let args = build_preprocess_args(&parsed);
    let at = args
        .iter()
        .position(|arg| arg == "/imsvc")
        .expect("/imsvc kept");
    assert_eq!(args[at + 1], "/home/u/.cache/cargo-xwin/xwin/crt/include");
}

#[test]
fn clang_cl_dash_system_include_consumes_only_its_value() {
    let parsed = CcArgs::parse(&s(&[
        "clang-cl",
        "-c",
        "-imsvc",
        "/sdk/include",
        "/kache-unknown",
        "foo.c",
    ]))
    .unwrap();
    let unsupported = parsed
        .refuse_reasons(&[])
        .iter()
        .map(|reason| reason.description())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(unsupported.contains("/kache-unknown"), "{unsupported}");
    assert!(!unsupported.contains("/sdk/include"), "{unsupported}");
    let args = build_preprocess_args(&parsed);
    let at = args.iter().position(|arg| arg == "-imsvc").unwrap();
    assert_eq!(args[at + 1], "/sdk/include");
}

#[test]
fn clang_cl_double_dash_as_a_flag_value_does_not_end_classification() {
    let reasons = refuse_descriptions(&["clang-cl", "-c", "-I", "--", "/kache-unknown", "foo.c"]);
    assert!(
        reasons
            .iter()
            .any(|reason| reason.contains("/kache-unknown")),
        "a consumed value cannot hide the following unsupported flag: {reasons:?}"
    );
}

#[test]
fn clang_cl_double_dash_does_not_hide_untracked_inputs() {
    for input in ["/abs/extra.ll", "/kache-unknown", "-kache-unknown"] {
        let parsed = CcArgs::parse(&s(&["clang-cl", "-c", "a.c", "--", input])).unwrap();
        assert_eq!(parsed.sources, vec![PathBuf::from("a.c")]);
        assert!(
            classify_and_trace_cc_flags(&parsed, &[]).contains(&input),
            "an untracked input after -- must refuse: {input}"
        );
    }
}

#[test]
fn clang_cl_double_dash_keeps_the_single_source_contract() {
    let reasons = refuse_descriptions(&["clang-cl", "-c", "a.c", "--", "/abs/extra.c"]);
    assert!(
        reasons.iter().any(|reason| reason.contains("multi-source")),
        "tracked sources after -- still count toward the single-source limit: {reasons:?}"
    );
}

#[test]
fn gnu_double_dash_does_not_skip_unsupported_flags() {
    let reasons = refuse_descriptions(&["gcc", "-c", "a.c", "--", "-kache-unknown"]);
    assert!(
        reasons
            .iter()
            .any(|reason| reason.contains("-kache-unknown")),
        "GNU classification must keep its existing refusal after --: {reasons:?}"
    );
}

#[test]
fn linker_selection_is_keyed_with_warning_outcome_gates() {
    for compiler in ["gcc", "clang-cl"] {
        let raw_flags = |linker: Option<&str>| {
            let mut argv = s(&[compiler, "-c", "a.c", "-Werror"]);
            if let Some(flag) = linker {
                argv.push(flag.to_string());
            }
            let parsed = CcArgs::parse(&argv).unwrap();
            assert!(parsed.refuse_reasons(&[]).is_empty());
            cc_raw_flags_for_key(&parsed, &[])
        };
        let without_linker = raw_flags(None);
        let lld_link = raw_flags(Some("-fuse-ld=lld-link"));
        assert_eq!(
            lld_link,
            vec![b"-Werror".to_vec(), b"-fuse-ld=lld-link".to_vec()]
        );
        assert_ne!(without_linker, lld_link);
        assert_ne!(lld_link, raw_flags(Some("-fuse-ld=lld")));
    }
}
/// a build dir and a source that share only the
/// filesystem root must keep the source directories under `<CC_SOURCE>`.
/// Mapping the file's immediate parent flattens `__FILE__` to
/// `<CC_SOURCE>/location.cc`. These paths are not created; the maps are
/// lexical.
#[test]
fn cc_prefix_maps_anchor_root_source_at_its_first_directory() {
    let src = "/src/base/location.cc";
    let parsed = CcArgs::parse(&s(&["cc", "-c", src, "-o", "location.o"])).unwrap();
    let maps = cc_prefix_maps_for(&parsed, Path::new("/obj"));

    assert!(
        maps.iter()
            .any(|map| Path::new(&map.from) == Path::new("/src") && map.to == CC_SOURCE_SENTINEL),
        "root-anchored source must map /src to <CC_SOURCE>, got {maps:?}"
    );
    assert!(
        maps.iter()
            .all(|map| Path::new(&map.from) != Path::new("/src/base")),
        "must not map the source parent /src/base, got {maps:?}"
    );
    assert!(
        maps.iter()
            .all(|map| Path::new(&map.from) != Path::new("/")),
        "must not map the filesystem root, got {maps:?}"
    );

    let got = String::from_utf8(apply_cc_prefix_maps_to_bytes(
        src.as_bytes().to_vec(),
        &maps,
    ))
    .unwrap();
    assert!(
        got.ends_with("base/location.cc"),
        "source __FILE__ must keep the base/ parent dir, got {got:?} from {maps:?}"
    );
    assert_ne!(
        got,
        format!("{CC_SOURCE_SENTINEL}/location.cc"),
        "source path must not collapse to a flat <CC_SOURCE>, got {got:?}"
    );

    // More than one directory below the anchor. Stopping at the file's
    // parent, or one level above it, still drops part of the relative path.
    let deep = "/src/security/sandbox/chromium/base/location.cc";
    let deep_parsed = CcArgs::parse(&s(&["cc", "-c", deep, "-o", "location.o"])).unwrap();
    let deep_maps = cc_prefix_maps_for(&deep_parsed, Path::new("/obj"));
    assert!(
        deep_maps.iter().any(|map| {
            Path::new(&map.from) == Path::new("/src") && map.to == CC_SOURCE_SENTINEL
        }),
        "a deep source still anchors at /src, got {deep_maps:?}"
    );
    let deep_got = String::from_utf8(apply_cc_prefix_maps_to_bytes(
        deep.as_bytes().to_vec(),
        &deep_maps,
    ))
    .unwrap();
    assert!(
        deep_got.ends_with("security/sandbox/chromium/base/location.cc"),
        "relative path below /src must survive, got {deep_got:?} from {deep_maps:?}"
    );
    assert_ne!(
        deep_got,
        format!("{CC_SOURCE_SENTINEL}/location.cc"),
        "deep source must not collapse to a flat <CC_SOURCE>, got {deep_got:?}"
    );

    let direct = CcArgs::parse(&s(&["cc", "-c", "/src/foo.c", "-o", "foo.o"])).unwrap();
    let direct_maps = cc_prefix_maps_for(&direct, Path::new("/build"));
    assert!(
        direct_maps.iter().any(|map| {
            Path::new(&map.from) == Path::new("/src") && map.to == CC_SOURCE_SENTINEL
        }),
        "a file directly in /src still maps /src to <CC_SOURCE>, got {direct_maps:?}"
    );

    let with_base = cc_prefix_maps_cfg(
        &parsed,
        Path::new("/obj"),
        Some(Path::new("/src")),
        None,
        &[],
    );
    assert!(
        with_base
            .iter()
            .any(|map| { Path::new(&map.from) == Path::new("/src") && map.to == CC_BASE_SENTINEL }),
        "base dir /src must be mapped, got {with_base:?}"
    );
    assert!(
        with_base
            .iter()
            .all(|map| Path::new(&map.from) != Path::new("/src/base")),
        "a base dir of /src must not leave a more specific /src/base map, got {with_base:?}"
    );
}

/// `/var` and `/private/var` are one directory. Widening the anchor to `/var`
/// leaves the checkout id in the key, so a relocated clone misses.
#[cfg(unix)]
#[test]
fn cc_prefix_maps_keep_the_source_parent_when_var_and_private_var_meet() {
    let canonical = std::fs::canonicalize("/var").unwrap_or_else(|_| PathBuf::from("/var"));
    if canonical == Path::new("/var") {
        return;
    }
    let dir = std::env::temp_dir();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let via_private = dir.strip_prefix("/private").is_ok();
    if !via_private {
        return;
    }
    let via_var = PathBuf::from("/var").join(dir.strip_prefix("/private/var").unwrap());
    let cwd = dir.join("clone-a");
    let source_parent = via_var.join("clone-a/src");
    std::fs::create_dir_all(cwd.join("src")).unwrap();
    std::fs::create_dir_all(source_parent.as_path()).unwrap();
    let source = source_parent.join("foo.c");
    std::fs::write(&source, "int answer(void) { return 1; }\n").unwrap();
    let parsed =
        CcArgs::parse(&s(&["cc", "-c", &source.to_string_lossy(), "-o", "foo.o"])).unwrap();
    let maps = cc_prefix_maps_for(&parsed, &cwd);
    assert!(
        maps.iter()
            .all(|map| Path::new(&map.from) != Path::new("/var")
                && Path::new(&map.from) != Path::new("/private")),
        "a /var spelling must not anchor at the volume root, got {maps:?}"
    );
    assert!(
        maps.iter().any(|map| Path::new(&map.from) == source_parent),
        "the source parent must stay the <CC_SOURCE> anchor, got {maps:?}"
    );
    let _ = std::fs::remove_dir_all(dir.join("clone-a"));
}

#[test]
fn clang_runtime_driver_flags_are_cacheable_and_keyed() {
    let base = CcArgs::parse(&s(&["clang++", "-c", "unit.cc", "-Werror"])).unwrap();
    let with_flags = CcArgs::parse(&s(&[
        "clang++", "-c", "unit.cc", "-Werror", "-fuse-ld=lld",
        "--rtlib=compiler-rt", "--unwindlib=libunwind",
    ])).unwrap();
    assert!(with_flags.refuse_reasons(&[]).is_empty());
    assert_ne!(cc_raw_flags_for_key(&base, &[]), cc_raw_flags_for_key(&with_flags, &[]));
    for flag in ["--rtlib=compiler-rt", "--unwindlib=libunwind"] {
        let args = CcArgs::parse(&s(&["clang++", "-c", "unit.cc", "-Werror", flag])).unwrap();
        assert!(args.refuse_reasons(&[]).is_empty());
        assert!(cc_raw_flags_for_key(&args, &[]).contains(&flag.as_bytes().to_vec()));
        let changed = format!("{flag}-changed");
        let changed_args = CcArgs::parse(&s(&["clang++", "-c", "unit.cc", "-Werror", &changed])).unwrap();
        assert_ne!(cc_raw_flags_for_key(&args, &[]), cc_raw_flags_for_key(&changed_args, &[]));
    }
}

#[test]
fn chromium_codegen_flags_are_classified_and_keyed() {
    let flags = [
        "-fprofile-use=profile.profdata", "-fno-delete-null-pointer-checks",
        "-fno-strict-overflow", "-fno-ident", "-fno-lifetime-dse",
        "-fcrash-diagnostics-dir=crashes", "-mllvm", "-instcombine-lower-dbg-declare=0",
        "-mllvm", "-split-threshold-for-reg-with-hint=0", "-mllvm", "-inlinehint-threshold=360",
        "-flto=thin", "-fsplit-lto-unit", "-fwhole-program-vtables",
        "-fcomplete-member-pointers", "-mno-outline", "-no-canonical-prefixes",
        "--warning-suppression-mappings=warnings.txt", "-ftrivial-auto-var-init=zero",
        "-mmacos-version-min=13.0", "-fsanitize=array-bounds", "-fsanitize=return",
        "-fsanitize-trap=array-bounds", "-fsanitize-ignore-for-ubsan-feature=return",
        "-fmodule-name=//base:base_Private",
    ];
    let mut args = vec!["clang++", "-c", "unit.cc"];
    args.extend(flags);
    let parsed = CcArgs::parse(&s(&args)).unwrap();
    assert!(classify_and_trace_cc_flags(&parsed, &[]).is_empty());
    let raw = |flags: &[&str]| {
        let mut args = vec!["clang++", "-c", "unit.cc"];
        args.extend_from_slice(flags);
        cc_raw_flags_for_key(&CcArgs::parse(&s(&args)).unwrap(), &[])
    };
    assert_ne!(raw(&["-mllvm", "-inlinehint-threshold=360"]), raw(&["-mllvm", "-inlinehint-threshold=361"]));
    assert_ne!(raw(&["-flto=thin"]), raw(&["-flto=full"]));
    assert_eq!(raw(&["-fcrash-diagnostics-dir=one"]), raw(&["-fcrash-diagnostics-dir=two"]));
}

#[test]
fn chromium_linux_flags_are_classified_and_keyed() {
    let flags = [
        "-fPIE", "-fpie", "-fno-unique-section-names", "-funique-section-names",
        "-ffile-compilation-dir=.", "-Wa,--crel,--allow-experimental-crel", "-Wa,--crel",
        "-mamx-int8", "-mamx-tile", "-mavxvnniint8", "-mno-amx-tile", "-fno-sanitize=function",
    ];
    let mut args = vec!["clang++", "-c", "unit.cc"];
    args.extend(flags);
    let parsed = CcArgs::parse(&s(&args)).unwrap();
    assert!(classify_and_trace_cc_flags(&parsed, &[]).is_empty());
    let raw = |flags: &[&str]| {
        let mut args = vec!["clang++", "-c", "unit.cc"];
        args.extend_from_slice(flags);
        cc_raw_flags_for_key(&CcArgs::parse(&s(&args)).unwrap(), &[])
    };
    assert_ne!(raw(&["-fPIE"]), raw(&[]));
    assert_ne!(raw(&["-fPIE"]), raw(&["-fpie"]));
    assert_ne!(raw(&["-fno-unique-section-names"]), raw(&["-funique-section-names"]));
    assert_ne!(raw(&["-ffile-compilation-dir=."]), raw(&["-ffile-compilation-dir=/build"]));
    assert_ne!(raw(&["-Wa,--crel,--allow-experimental-crel"]), raw(&[]));
    assert_ne!(raw(&["-fno-sanitize=function"]), raw(&[]));
    for refused in ["-Wa,--crel,-adhln", "-Wa,--allow-experimental-crel,--gen-debug", "-Wa,--crelx"] {
        let parsed = CcArgs::parse(&s(&["clang++", "-c", "unit.cc", refused])).unwrap();
        assert!(!classify_and_trace_cc_flags(&parsed, &[]).is_empty(), "{refused}");
    }
}

#[cfg(unix)]
#[test]
fn chromium_file_flags_change_cache_key_with_contents() {
    let temp = tempfile::tempdir().unwrap();
    let fake_cc = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_cc_constant_output.sh");
    let source = temp.path().join("unit.c");
    std::fs::write(&source, "int x;\n").unwrap();
    let compiler = CcCompiler::new();
    let file_hasher = crate::cache_key::FileHasher::new();
    let normalizer = crate::path_normalizer::PathNormalizer::empty();
    let env = crate::invocation::InvocationEnv::capture();
    let cache = temp.path().join("cache");
    let ctx = KeyCtx { invocation_env: &env, file_hasher: &file_hasher, path_normalizer: &normalizer, cache_dir: &cache, key_salt: None, key_env_vars: &[], extra_inputs_digest: None, build_script_inputs_digest: None };
    let key = |flags: &[&str]| {
        let mut args = vec![fake_cc.to_string_lossy().into_owned(), "-c".into(), source.to_string_lossy().into_owned()];
        args.extend(flags.iter().map(|flag| flag.to_string()));
        compiler.key_for_test(&compiler.parse(&args).unwrap(), &ctx)
    };
    assert_ne!(key(&["-mllvm", "-inlinehint-threshold=360"]), key(&["-mllvm", "-inlinehint-threshold=361"]));
    assert_ne!(key(&["-flto=thin"]), key(&["-flto=full"]));
    assert_eq!(key(&["-fcrash-diagnostics-dir=one"]), key(&["-fcrash-diagnostics-dir=two"]));
    let fake_clang = temp.path().join("clang");
    std::os::unix::fs::symlink(&fake_cc, &fake_clang).unwrap();
    for (driver, prefix) in [
        (&fake_clang, "-fprofile-use="),
        (&fake_clang, "-fprofile-instr-use="),
        (&fake_clang, "-fprofile-sample-use="),
        (&fake_cc, "--warning-suppression-mappings="),
        (&fake_clang, "-fsanitize-ignorelist="),
    ] {
        let input = temp.path().join("input");
        std::fs::write(&input, "first").unwrap();
        let parsed = compiler.parse(&[driver.to_string_lossy().into_owned(), "-c".into(), source.to_string_lossy().into_owned(), format!("{prefix}{}", input.display())]).unwrap();
        let first = compiler.key_for_test(&parsed, &ctx);
        std::fs::write(&input, "second content").unwrap();
        assert_ne!(first, compiler.key_for_test(&parsed, &ctx), "{prefix}");
    }
    let input = temp.path().join("input");
    let gcc_profile = compiler.parse(&[fake_cc.to_string_lossy().into_owned(), "-c".into(), source.to_string_lossy().into_owned(), format!("-fprofile-use={}", input.display())]).unwrap();
    let before = compiler.key_for_test(&gcc_profile, &ctx);
    std::fs::write(&input, "third content").unwrap();
    assert_ne!(compiler.key_for_test(&gcc_profile, &ctx), before, "gcc profile data is keyed by content");
    let with_dir = compiler.parse(&[fake_cc.to_string_lossy().into_owned(), "-c".into(), source.to_string_lossy().into_owned(), format!("-fprofile-use={}", input.display()), "-fprofile-dir=pd".into()]).unwrap();
    assert!(compiler.cache_key_with(&with_dir, &ctx, CcKeyDiscovery::Expansion).is_err_and(|e| e.to_string().contains("-fprofile-dir")));
}

#[test]
fn gnu_response_files_split_like_gcc_and_clang() {
    let split = |body: &str| gnu_response_file_arguments(body).unwrap();
    assert_eq!(split(" -c\tu.c \n -o u.o\n"), ["-c", "u.c", "-o", "u.o"]);
    assert_eq!(split("-DNAME='a b' \"-I dir/with space\""), ["-DNAME=a b", "-I dir/with space"]);
    assert_eq!(split(r#"a\ b "c\"d" 'e\'f' g"h i"j"#), ["a b", "c\"d", "e'f", "gh ij"]);
    assert!(split("  \n").is_empty());
    for refused in ["a \"\" b", "a ''", "a\\\nb", "a\\", "a\r\nb", "a\x0Bb", "a\x0Cb"] {
        assert!(gnu_response_file_arguments(refused).is_err(), "{refused:?}");
    }
}

#[test]
fn response_files_expand_for_gnu_drivers_only_and_refuse_when_unsafe() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("args.rsp"), "-DV=1 -c u.c -o u.o\n").unwrap();
    std::fs::write(temp.path().join("nested.rsp"), "@args.rsp\n").unwrap();
    std::fs::write(temp.path().join("empty.rsp"), "\"\"\n").unwrap();
    let env = crate::invocation::InvocationEnv::from_parts(
        std::iter::empty::<(String, String)>(),
        Some(temp.path().to_path_buf()),
        None,
        temp.path().to_path_buf(),
    );
    let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    assert_eq!(
        cc_args_with_response_files(&args(&["gcc", "-O2", "@args.rsp"]), &env).map(|value| value.0),
        Some(args(&["gcc", "-O2", "-DV=1", "-c", "u.c", "-o", "u.o"]))
    );
    assert_eq!(cc_args_with_response_files(&args(&["gcc", "-c", "u.c"]), &env), None);
    assert_eq!(cc_args_with_response_files(&args(&["clang-cl", "@args.rsp"]), &env), None);
    for unsafe_file in ["@empty.rsp", "@missing.rsp"] {
        assert_eq!(cc_args_with_response_files(&args(&["gcc", unsafe_file]), &env), None, "{unsafe_file}");
    }

    let compiler = CcCompiler::for_invocation(Vec::new(), &env);
    let parsed = compiler.parse(&args(&["gcc", "@args.rsp"])).unwrap();
    assert!(parsed.refuse_reasons(&[]).is_empty(), "{:?}", parsed.refuse_reasons(&[]));
    assert_eq!(parsed.rest, args(&["-DV=1", "-c", "u.c", "-o", "u.o"]));
    let nested = compiler.parse(&args(&["gcc", "-c", "@nested.rsp"])).unwrap();
    assert!(nested.refuse_reasons(&[]).is_empty());
    assert_eq!(nested.response_file_digests.len(), 2);
}

#[test]
fn nested_response_files_use_cwd_and_key_every_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("sub")).unwrap();
    fs::write(root.join("sub/outer.rsp"), "@inner.rsp -c u.c -o u.o\n").unwrap();
    fs::write(root.join("sub/inner.rsp"), "-DV=99\n").unwrap();
    fs::write(root.join("inner.rsp"), "@leaf.rsp -DV=1\n").unwrap();
    fs::write(root.join("leaf.rsp"), "-O2\n").unwrap();
    let env = InvocationEnv::from_parts([("PATH", "")], Some(root.to_path_buf()), None, root.to_path_buf());
    let compiler = CcCompiler::for_invocation(Vec::new(), &env);
    let parse = || compiler.parse(&s(&["gcc", "@sub/outer.rsp"])).unwrap();
    let first = parse();
    assert!(first.refuse_reasons(&[]).is_empty());
    assert_eq!(first.rest, s(&["-O2", "-DV=1", "-c", "u.c", "-o", "u.o"]));
    assert_eq!(first.response_file_digests.len(), 3);
    let key = cc_raw_flags_for_key(&first, &[]);
    fs::write(root.join("leaf.rsp"), "  -O2\n").unwrap();
    let whitespace = parse();
    assert_eq!(first.rest, whitespace.rest);
    assert_ne!(key, cc_raw_flags_for_key(&whitespace, &[]));
    fs::write(root.join("inner.rsp"), "-DV=2\n").unwrap();
    assert_ne!(key, cc_raw_flags_for_key(&parse(), &[]));
    fs::write(root.join("inner.rsp"), " \n").unwrap();
    assert!(parse().refuse_reasons(&[]).is_empty());
    fs::write(root.join("inner.rsp"), "-O2 -O2\n").unwrap();
    fs::write(root.join("sub/outer.rsp"), "@inner.rsp @inner.rsp -c u.c -o u.o\n").unwrap();
    assert_eq!(parse().response_file_digests.len(), 3);
    for bad in ["@inner.rsp", "@missing.rsp", "--rsp-quoting=windows", "--config=x.cfg", "--", "\"\"", "a\r\nb", "x\0y", "-DA=1\x0B-oreal.o"] {
        fs::write(root.join("inner.rsp"), bad).unwrap();
        assert!(!parse().refuse_reasons(&[]).is_empty(), "{bad:?}");
    }
    fs::write(root.join("flags.rsp"), "-c -o u.o\n").unwrap();
    let separated = compiler.parse(&s(&["gcc", "@flags.rsp", "--", "u.c"])).unwrap();
    assert!(separated.refuse_reasons(&[]).is_empty());
    assert_eq!(separated.rest, s(&["-c", "-o", "u.o", "--", "u.c"]));
    fs::write(root.join("inner.rsp"), " ".repeat(1_048_577)).unwrap();
    assert!(!parse().refuse_reasons(&[]).is_empty());
}

#[cfg(unix)]
#[test]
fn explicit_module_consumers_key_every_module_file_they_can_load() {
    let temp = tempfile::tempdir().unwrap();
    let fake_clang = temp.path().join("clang++");
    std::os::unix::fs::symlink(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_cc_constant_output.sh"), &fake_clang).unwrap();
    let source = temp.path().join("use.cpp");
    std::fs::write(&source, "import M;\n").unwrap();
    let prebuilt = temp.path().join("pre");
    std::fs::create_dir(&prebuilt).unwrap();
    let module = temp.path().join("M.pcm");
    let compiler = CcCompiler::new();
    let file_hasher = crate::cache_key::FileHasher::new();
    let normalizer = crate::path_normalizer::PathNormalizer::empty();
    let env = crate::invocation::InvocationEnv::capture();
    let cache = temp.path().join("cache");
    let ctx = KeyCtx { invocation_env: &env, file_hasher: &file_hasher, path_normalizer: &normalizer, cache_dir: &cache, key_salt: None, key_env_vars: &[], extra_inputs_digest: None, build_script_inputs_digest: None };
    let key = |flag: String| {
        let parsed = compiler
            .parse(&[fake_clang.to_string_lossy().into_owned(), "-std=c++20".into(), "-c".into(), source.to_string_lossy().into_owned(), flag])
            .unwrap();
        assert!(parsed.refuse_reasons(&[]).is_empty());
        compiler.key_for_test(&parsed, &ctx)
    };
    let named = || key(format!("-fmodule-file=M={}", module.display()));
    let absent = named();
    std::fs::write(&module, "module bytes").unwrap();
    let present = named();
    assert_ne!(absent, present);
    std::fs::write(&module, "rebuilt module bytes").unwrap();
    assert_ne!(present, named());
    assert_ne!(named(), key(format!("-fmodule-file={}", module.display())));

    let dir = || key(format!("-fprebuilt-module-path={}", prebuilt.display()));
    let empty = dir();
    std::fs::write(prebuilt.join("notes.txt"), "not a module").unwrap();
    assert_eq!(empty, dir());
    std::fs::write(prebuilt.join("M.pcm"), "module bytes").unwrap();
    let added = dir();
    assert_ne!(empty, added);
    std::fs::rename(prebuilt.join("M.pcm"), prebuilt.join("N.pcm")).unwrap();
    let renamed = dir();
    assert_ne!(added, renamed);
    std::fs::write(prebuilt.join("N.pcm"), "rebuilt module bytes").unwrap();
    assert_ne!(renamed, dir());
    std::fs::remove_dir_all(&prebuilt).unwrap();
    assert_ne!(empty, dir());
}

#[test]
fn leading_include_names_stop_at_the_first_token() {
    let text = b"/* a\n comment */ #include \"a.h\"\n// x\n#  include_next <b/c.h>\n%:import \"d.h\"\n#define X 1\nint x;\n#include \"late.h\"\n";
    assert_eq!(cc_leading_include_names(text).unwrap(), ["a.h", "b/c.h", "d.h"]);
    assert_eq!(cc_leading_include_names(b"#include \\\n \"spliced.h\"\n").unwrap(), ["spliced.h"]);
    assert!(cc_leading_include_names(b"#include CONFIG\n").is_none());
    assert!(cc_leading_include_names(b"int x;\n#include CONFIG\n").unwrap().is_empty());
    assert!(cc_leading_include_names(b"#if 0\nignored tokens\n#endif\n#include \"h.h\"\n").is_none());
    assert!(cc_leading_include_names(b"#ifdef X\nint y;\n#endif\n#include \"h.h\"\n").is_none());
    assert_eq!(
        cc_leading_include_names(b"#ifndef G\n#define G\n#include \"a.h\"\n#endif\n#include \"b.h\"\nint x;\n").unwrap(),
        ["a.h", "b.h"]
    );
    assert_eq!(
        cc_leading_include_names(b"#if 1\n#endif\n#ifdef\tX\n#endif\n#include \"h.h\"\nint x;\n#if 0\nz\n#endif\n").unwrap(),
        ["h.h"]
    );
    assert_eq!(cc_leading_include_names(b"#iffy\n#endiffy\nint x;\n#include \"h.h\"\n").unwrap(), Vec::<String>::new());
}

#[test]
fn implicit_precompiled_headers_key_every_candidate_the_compiler_can_load() {
    let temp = tempfile::tempdir().unwrap();
    let mock = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock_cc_constant_output.sh");
    let gcc = temp.path().join("gcc");
    let clang = temp.path().join("clang");
    std::os::unix::fs::symlink(&mock, &gcc).unwrap();
    std::os::unix::fs::symlink(&mock, &clang).unwrap();
    let (pch, inc) = (temp.path().join("pch"), temp.path().join("inc"));
    std::fs::create_dir(&pch).unwrap();
    std::fs::create_dir(&inc).unwrap();
    let source = temp.path().join("v.c");
    std::fs::write(&source, "#include \"h.h\"\nint v;\n").unwrap();
    let compiler = CcCompiler::new();
    let hasher = crate::cache_key::FileHasher::new();
    let key = |program: &Path, family: ToolFamily, extra: &[String]| {
        let mut argv = vec![program.display().to_string(), format!("-I{}", pch.display()), format!("-I{}", inc.display())];
        argv.extend(extra.iter().cloned());
        argv.extend(["-c".to_string(), source.display().to_string()]);
        let parsed = compiler.parse(&argv).unwrap();
        assert_eq!(parsed.family, family);
        cc_implicit_pch_key(&parsed, &hasher).unwrap()
    };
    let gnu = || key(&gcc, ToolFamily::Gnu, &[]);

    assert_eq!(gnu(), None);
    std::fs::write(inc.join("h.h.gch"), "one").unwrap();
    let beside_header = gnu().unwrap();
    std::fs::write(pch.join("h.h.gch"), "two!").unwrap();
    let both = gnu().unwrap();
    assert_ne!(beside_header, both);
    std::fs::remove_file(inc.join("h.h.gch")).unwrap();
    let earlier = gnu().unwrap();
    assert_ne!(both, earlier);
    std::fs::write(pch.join("h.h.gch"), "three!!").unwrap();
    assert_ne!(earlier, gnu().unwrap());
    std::fs::remove_file(pch.join("h.h.gch")).unwrap();
    std::fs::create_dir(pch.join("h.h.gch")).unwrap();
    std::fs::write(pch.join("h.h.gch/a"), "variant").unwrap();
    let variants = gnu().unwrap();
    std::fs::write(pch.join("h.h.gch/b"), "variant").unwrap();
    assert_ne!(variants, gnu().unwrap());
    std::fs::remove_dir_all(pch.join("h.h.gch")).unwrap();
    assert_eq!(gnu(), None);

    let forced = temp.path().join("f.h");
    let include = ["-include".to_string(), forced.display().to_string()];
    assert_eq!(key(&gcc, ToolFamily::Gnu, &include), None);
    std::fs::write(temp.path().join("f.h.gch"), "forced").unwrap();
    assert!(key(&gcc, ToolFamily::Gnu, &include).is_some());
    let long = [format!("--include={}", forced.display())];
    assert!(key(&gcc, ToolFamily::Gnu, &long).is_some());
    std::fs::remove_file(temp.path().join("f.h.gch")).unwrap();

    std::fs::write(&source, "#include CONFIG\nint v;\n").unwrap();
    let unknown = gnu().unwrap();
    std::fs::write(inc.join("config.h.gch"), "spelled by a macro").unwrap();
    assert_ne!(gnu().unwrap(), unknown);
    std::fs::remove_file(inc.join("config.h.gch")).unwrap();

    // Text that `#if 0` skips is not the first token: GCC still loads
    // h.h.gch, so the scan cannot stop there.
    std::fs::write(&source, "#if 0\nignored tokens\n#endif\n#include \"h.h\"\nint v;\n").unwrap();
    assert_eq!(gnu(), Some(unknown.clone()));
    std::fs::write(pch.join("h.h.gch"), "one").unwrap();
    let appeared = gnu().unwrap();
    assert_ne!(appeared, unknown);
    std::fs::write(pch.join("h.h.gch"), "three!!").unwrap();
    assert_ne!(gnu().unwrap(), appeared);
    std::fs::remove_file(pch.join("h.h.gch")).unwrap();
    std::fs::write(inc.join("config.h.gch"), "spelled by a macro").unwrap();
    std::fs::write(&source, "#include \"h.h\"\nint v;\n").unwrap();
    std::fs::write(inc.join("h.h.gch"), "one").unwrap();

    // A driver named for GCC may be clang (Apple's `cc`), so clang's `.pch`
    // candidate counts for it too.
    std::fs::write(temp.path().join("f.h.pch"), "clang pch").unwrap();
    assert!(key(&gcc, ToolFamily::Gnu, &include).is_some());
    std::fs::remove_file(temp.path().join("f.h.pch")).unwrap();

    // clang loads only the driver's `-include` candidates.
    let clang_key = |extra: &[String]| key(&clang, ToolFamily::Clang, extra);
    assert_eq!(clang_key(&[]), None);
    assert_eq!(clang_key(&include), None);
    std::fs::write(temp.path().join("f.h.pch"), "clang pch").unwrap();
    let pch_only = clang_key(&include).unwrap();
    std::fs::write(temp.path().join("f.h.gch"), "clang gch").unwrap();
    assert_ne!(pch_only, clang_key(&include).unwrap());
}

/// The include-resolution digest a memo is checked against must not depend
/// on the order its read set arrives in: preprocessing reports inclusion
/// order, a memo the order its shared rows were first recorded. It must
/// still tell apart which header's probe found its name.
#[test]
fn shadowing_digest_is_independent_of_read_set_order() {
    let temp = tempfile::tempdir().unwrap();
    let (parsed, source, _) = probing_unit(temp.path(), "int x;\n");
    let headers = ["one", "two"].map(|dir| {
        let dir = temp.path().join(dir);
        fs::create_dir(&dir).unwrap();
        let header = dir.join("probe.h");
        fs::write(&header, "#if __has_include(\"optional.h\")\n#endif\n").unwrap();
        header
    });
    let digest = |inputs: &[PathBuf]| digest_cc_include_shadowing(&parsed, inputs).unwrap();
    let forward = [source.clone(), headers[0].clone(), headers[1].clone()];
    let backward = [headers[1].clone(), source.clone(), headers[0].clone(), headers[1].clone()];

    let first = headers[0].with_file_name("optional.h");
    fs::write(&first, "").unwrap();
    assert_eq!(digest(&forward), digest(&backward));
    let found_by_first = digest(&forward);
    fs::remove_file(&first).unwrap();
    fs::write(headers[1].with_file_name("optional.h"), "").unwrap();
    assert_eq!(digest(&forward), digest(&backward));
    assert_ne!(
        digest(&forward),
        found_by_first,
        "which header's probe found the name is part of the resolution"
    );
}

/// The probes a read set makes are recorded under its contents: a unit that
/// reads the same bytes again takes them from the record instead of the
/// scans, and changing a header's bytes names another record.
#[test]
fn header_probe_resolution_is_reused_by_content_and_redone_on_change() {
    let temp = tempfile::tempdir().unwrap();
    let (parsed, source, include) = probing_unit(temp.path(), "int x;\n");
    let header = include.join("probe.h");
    fs::write(&header, "#if __has_include(<one.h>)\n#endif\n").unwrap();
    let db = temp.path().join("index.db");
    let inputs = [source, header.clone()];
    let probed = |hasher: &crate::cache_key::FileHasher<'_>| {
        let mut names = cc_shadowing_names(&parsed, &inputs, &[], hasher)
            .unwrap()
            .probes
            .into_iter()
            .map(|probe| probe.name.display().to_string())
            .collect::<Vec<_>>();
        names.dedup();
        names
    };
    let first = crate::cache_key::FileHasher::persistent(&db);
    assert_eq!(probed(&first), ["one.h"]);

    let hasher = crate::cache_key::FileHasher::persistent(&db);
    let contents = hasher
        .cc_content_hashes(&inputs.iter().map(|path| path.to_path_buf()).collect::<Vec<_>>())
        .unwrap();
    let read_set = cc_probe_read_set(&contents, "");
    let planted = CcReadSetProbes {
        arguments: Vec::new(),
        inputs: vec![(
            contents[1].clone(),
            vec![CcHeaderProbe {
                name: PathBuf::from("recorded.h"),
                quoted: false,
            }],
        )],
    };
    hasher.record_cc_probe_resolution(&read_set, &deser_json::to_string(&planted).unwrap());
    assert_eq!(
        probed(&crate::cache_key::FileHasher::persistent(&db)),
        ["recorded.h"],
        "the same bytes take the recorded resolution"
    );

    fs::write(&header, "#if __has_include(<two.h>)\n#endif\n").unwrap();
    assert_eq!(probed(&crate::cache_key::FileHasher::persistent(&db)), ["two.h"]);
}

/// A base dir spelled through `..` gives a memo's inputs that spelling when
/// they are unmapped, while the preprocessor reports the `-I` spelling. Both
/// name one header, so the include resolution they describe must agree, or
/// every memo hit under such a base dir preprocesses again.
#[test]
fn shadowing_digest_is_independent_of_a_dot_dot_base_dir_spelling() {
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap();
    let (parsed, source, include) = probing_unit(&root, "int x;\n");
    fs::create_dir_all(include.join("sub")).unwrap();
    fs::create_dir_all(root.join("build")).unwrap();
    let header = include.join("sub/h.h");
    fs::write(&header, "int h;\n").unwrap();
    let base = root.join("build/..");
    let maps = cc_prefix_maps_cfg(&parsed, &root, Some(&base), None, &[]);
    let dotted = base.join(header.strip_prefix(&root).unwrap());
    let digest = |inputs: &[PathBuf]| {
        let names =
            cc_shadowing_names(&parsed, inputs, &maps, &crate::cache_key::FileHasher::new())
                .unwrap();
        digest_cc_shadowing_names(&parsed, &names).unwrap()
    };
    assert_eq!(
        digest(&[source.clone(), dotted]),
        digest(&[source, header])
    );
}

/// A compiler named bare and found on PATH is the compiler its absolute
/// path names: a `cc` shim resolves `/usr/bin/cc`, `kache cc` keeps `cc`,
/// and the two must find one another's read sets. The name itself still
/// keys, since it selects the driver mode.
#[cfg(unix)]
#[test]
fn memo_key_follows_the_compiler_found_not_how_it_was_spelled() {
    let dir = tempfile::tempdir().unwrap();
    let exe = std::env::current_exe().unwrap();
    for name in ["memo-cc", "memo-c++"] {
        std::os::unix::fs::symlink(&exe, dir.path().join(name)).unwrap();
    }
    let key = |program: String| {
        let mut parsed =
            CcArgs::parse(&[program, "-c".to_string(), "memo-source.c".to_string()]).unwrap();
        parsed.invocation_env.set("PATH", dir.path().to_str().unwrap());
        cc_preprocess_memo_key(&parsed, &[], "test compiler version").unwrap()
    };
    let bare = key("memo-cc".to_string());
    assert_eq!(bare, key(dir.path().join("memo-cc").display().to_string()));
    assert_ne!(bare, key("memo-c++".to_string()));
}

#[test]
fn a_header_scan_parsed_once_is_not_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let header = dir.path().join("probe.h");
    std::fs::write(
        &header,
        format!(
            "#if __has_include(<{}/absent.h>)\n#endif\n",
            dir.path().display()
        ),
    )
    .unwrap();
    let inputs = vec![header.clone()];
    let file_hasher = crate::cache_key::FileHasher::new();
    let contents = file_hasher.cc_content_hashes(&inputs).unwrap();
    let first = cc_resolve_read_set_probes(&inputs, &contents, "", &file_hasher).unwrap();
    assert_eq!(first.inputs.len(), 1, "the header's probe was not resolved");

    std::fs::remove_file(&header).unwrap();
    let again = cc_resolve_read_set_probes(
        &inputs,
        &contents,
        "",
        &crate::cache_key::FileHasher::new(),
    )
    .unwrap();
    assert_eq!(
        deser_json::to_string(&again).unwrap(),
        deser_json::to_string(&first).unwrap()
    );
}

#[test]
fn the_header_scan_cache_starts_over_at_its_budget() {
    let mut cache = CcHeaderScanCache {
        scans: Default::default(),
        bytes: 0,
    };
    let scan = || std::sync::Arc::new(CcHeaderAnalysis {
        probes: None,
        timestamp: cc_timestamp_scan_record("content", false),
    });
    cache.insert("a".into(), scan(), 6, 20);
    cache.insert("b".into(), scan(), 6, 20);
    assert_eq!(cache.bytes, 12);
    cache.insert("b".into(), scan(), 6, 20);
    assert_eq!(cache.bytes, 12, "a scan kept again is not counted twice");
    assert_eq!(cache.scans.len(), 2);
    cache.insert("c".into(), scan(), 8, 20);
    assert_eq!(cache.bytes, 20, "a scan that fits the budget exactly is kept");
    cache.insert("d".into(), scan(), 1, 20);
    assert_eq!(cache.bytes, 1);
    assert!(cache.scans.contains_key("d"));
    assert!(!cache.scans.contains_key("a"));
}

#[test]
fn only_declared_base_dirs_key_the_probe_cwd() {
    let map = |from: &str, to: &str| CcPrefixMap {
        from: from.to_string(),
        to: to.to_string(),
    };
    let maps = [
        map("/r/base", CC_BASE_SENTINEL),
        map("/r/configured", "/kache/base-dir-0"),
        map("/r/base/build", CC_BUILD_SENTINEL),
        map("/r/base/src", CC_SOURCE_SENTINEL),
        map("/sdk", CC_SDKROOT_SENTINEL),
    ];
    assert_eq!(
        cc_declared_base_dirs(&maps),
        [
            ("/r/base".to_string(), CC_BASE_SENTINEL.to_string()),
            ("/r/configured".to_string(), "/kache/base-dir-0".to_string()),
        ]
    );
}

#[test]
fn driver_files_are_keyed_by_content_and_refuse_searched_or_nested_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    let parsed = CcArgs::parse_for(&s(&["gcc", "-c", "u.c", "-o", "u.o"]), &env).unwrap();
    let digest = |prefix: &str, path: &str| cc_driver_file_digest(&parsed, prefix, path);
    fs::write(dir.path().join("a.specs"), "*cpp_unique_options:\n+ -DA=1\n").unwrap();
    let first = digest("-specs=", "./a.specs").unwrap();
    fs::write(dir.path().join("a.specs"), "*cpp_unique_options:\n+ -DA=2\n").unwrap();
    assert_ne!(digest("-specs=", "./a.specs").unwrap(), first);
    assert!(digest("-specs=", "a.specs").is_err());
    for include in ["%include <x.specs>\n", "%:include(x.specs)\n"] {
        fs::write(dir.path().join("a.specs"), include).unwrap();
        assert!(digest("--specs=", "./a.specs").is_err(), "{include}");
    }
    fs::write(dir.path().join("a.cfg"), "-DCFG=1\n").unwrap();
    assert!(digest("--config=", "./a.cfg").is_ok());
    assert!(digest("--config=", "a.cfg").is_err());
    fs::write(dir.path().join("a.cfg"), "-DCFG=1 @other.cfg\n").unwrap();
    assert!(digest("--config=", "./a.cfg").is_err());
    assert!(digest("--config=", "./missing.cfg").is_err());
    for flag in ["-specs=./a.specs", "--specs=/abs/a.specs", "--config=./a.cfg"] {
        let parsed = CcArgs::parse_for(&s(&["gcc", flag, "-c", "u.c", "-o", "u.o"]), &env).unwrap();
        assert!(parsed.refuse_reasons(&[]).is_empty(), "{flag}: {:?}", parsed.refuse_reasons(&[]));
    }
}

#[test]
fn profile_use_keys_the_profile_the_driver_reads() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    let digest = |args: &[&str]| cc_profile_use_digest(&CcArgs::parse_for(&s(args), &env).unwrap());
    assert_eq!(digest(&["gcc", "-c", "u.c", "-o", "out/u.o"]).unwrap(), None);
    let beside = digest(&["gcc", "-fprofile-use", "-c", "u.c", "-o", "out/u.o"]).unwrap().unwrap();
    fs::create_dir(dir.path().join("out")).unwrap();
    fs::write(dir.path().join("out/u.gcda"), "counts-1").unwrap();
    let present = digest(&["gcc", "-fprofile-use", "-c", "u.c", "-o", "out/u.o"]).unwrap().unwrap();
    assert_ne!(beside, present);
    fs::write(dir.path().join("out/u.gcda"), "counts-2").unwrap();
    assert_ne!(digest(&["gcc", "-fprofile-use", "-c", "u.c", "-o", "out/u.o"]).unwrap().unwrap(), present);
    fs::create_dir_all(dir.path().join("prof/sub")).unwrap();
    fs::write(dir.path().join("prof/#a#u.gcda"), "one").unwrap();
    let tree = digest(&["gcc", "-fprofile-use=prof", "-c", "u.c", "-o", "u.o"]).unwrap().unwrap();
    fs::write(dir.path().join("prof/sub/#b#v.gcda"), "two").unwrap();
    let grown = digest(&["gcc", "-fprofile-use=prof", "-c", "u.c", "-o", "u.o"]).unwrap().unwrap();
    assert_ne!(tree, grown);
    fs::rename(dir.path().join("prof/#a#u.gcda"), dir.path().join("prof/#a#w.gcda")).unwrap();
    assert_ne!(digest(&["gcc", "-fprofile-use=prof", "-c", "u.c", "-o", "u.o"]).unwrap().unwrap(), grown);
    assert!(digest(&["gcc", "-fprofile-use", "-fprofile-dir=prof", "-c", "u.c", "-o", "u.o"]).is_err());
    let clang = digest(&["clang", "-fprofile-use", "-c", "u.c", "-o", "u.o"]).unwrap().unwrap();
    fs::write(dir.path().join("default.profdata"), "indexed").unwrap();
    assert_ne!(digest(&["clang", "-fprofile-use", "-c", "u.c", "-o", "u.o"]).unwrap().unwrap(), clang);
    assert_eq!(digest(&["clang", "-fprofile-use=x.profdata", "-c", "u.c"]).unwrap(), None);
}

#[test]
fn profile_use_keys_the_last_named_directory_gcc_reads() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    let digest = |args: &[&str]| cc_profile_use_digest(&CcArgs::parse_for(&s(args), &env).unwrap());
    for name in ["first", "second"] {
        fs::create_dir(dir.path().join(name)).unwrap();
        fs::write(dir.path().join(name).join("u.gcda"), "counts").unwrap();
    }
    let both = ["gcc", "-fprofile-use=first", "-fprofile-use=second", "-c", "u.c", "-o", "u.o"];
    let then_bare = ["gcc", "-fprofile-use=first", "-fprofile-use=second", "-fprofile-use", "-c", "u.c", "-o", "u.o"];
    let before = digest(&both).unwrap().unwrap();
    assert_eq!(digest(&then_bare).unwrap().unwrap(), before);
    fs::write(dir.path().join("second/u.gcda"), "edited").unwrap();
    assert_ne!(digest(&both).unwrap().unwrap(), before);
    assert_ne!(digest(&then_bare).unwrap().unwrap(), before);
    let first_only = digest(&["gcc", "-fprofile-use=second", "-fprofile-use=first", "-c", "u.c", "-o", "u.o"]).unwrap().unwrap();
    fs::write(dir.path().join("second/u.gcda"), "edited-again").unwrap();
    assert_eq!(
        digest(&["gcc", "-fprofile-use=second", "-fprofile-use=first", "-c", "u.c", "-o", "u.o"]).unwrap().unwrap(),
        first_only,
    );
}

#[cfg(unix)]
#[test]
fn profile_use_walk_refuses_directory_symlinks_and_special_files() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    let digest = || {
        cc_profile_use_digest(&CcArgs::parse_for(&s(&["gcc", "-fprofile-use=prof", "-c", "u.c", "-o", "u.o"]), &env).unwrap())
    };
    fs::create_dir_all(dir.path().join("real")).unwrap();
    fs::write(dir.path().join("real/u.gcda"), "counts").unwrap();
    std::os::unix::fs::symlink("real", dir.path().join("prof")).unwrap();
    let through_root = digest().unwrap().unwrap();
    fs::write(dir.path().join("real/u.gcda"), "edited").unwrap();
    assert_ne!(digest().unwrap().unwrap(), through_root);
    std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("real/loop")).unwrap();
    let cycle = digest().unwrap_err().to_string();
    assert!(cycle.contains("symlinked directory"), "{cycle}");
    fs::remove_file(dir.path().join("real/loop")).unwrap();
    let fifo = dir.path().join("real/pipe.gcda");
    let status = std::process::Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(status.success());
    let special = digest().unwrap_err().to_string();
    assert!(special.contains("not a regular file"), "{special}");
}

#[test]
fn vfs_overlays_outside_the_external_name_subset_refuse() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    let parsed = CcArgs::parse_for(&s(&["clang", "-ivfsoverlay", "vfs.json", "-c", "u.c", "-o", "u.o"]), &env).unwrap();
    let file = |extra: &str| format!(r#"{{"name": "h.h", "type": "file", "external-contents": "real/h.h"{extra}}}"#);
    let overlay = |top: &str, entry: &str| {
        format!(r#"{{"version": 0{top}, "roots": [{{"name": "virt", "type": "directory", "contents": [{entry}]}}]}}"#)
    };
    for refused in [
        overlay("", &file(r#", "use-external-name": false"#)),
        overlay("", &format!(r#"{{"name": "d", "type": "directory", "contents": [{}]}}"#, file(r#", "use-external-name": false"#))),
        overlay("", &file(r#", "use-external-name": "true""#)),
        overlay(r#", "use-external-names": "true""#, &file("")),
        overlay(r#", "fallthrough": false"#, &file("")),
        overlay(r#", "redirecting-with": "fallback""#, &file("")),
        overlay("", &file(r#", "bogus": 1"#)),
        overlay("", r#"{"name": "h.h", "type": "symlink"}"#),
        r#"{"version": 1, "roots": []}"#.to_string(),
        "version: 0\nroots: []\n".to_string(),
        "[]".to_string(),
    ] {
        fs::write(dir.path().join("vfs.json"), &refused).unwrap();
        assert!(cc_vfs_overlay_digest(&parsed, "vfs.json").is_err(), "{refused}");
    }
    for accepted in [
        overlay("", &file("")),
        overlay("", &file(r#", "use-external-name": true"#)),
        overlay(r#", "use-external-names": true, "case-sensitive": false, "overlay-relative": true"#, &file("")),
    ] {
        fs::write(dir.path().join("vfs.json"), &accepted).unwrap();
        assert!(cc_vfs_overlay_digest(&parsed, "vfs.json").is_ok(), "{accepted}");
    }
}

#[test]
fn vfs_overlays_are_keyed_by_content_and_virtual_names_refuse() {
    let dir = tempfile::tempdir().unwrap();
    let env = InvocationEnv::from_parts(
        [("PATH", "/absent")], Some(dir.path().into()), None, dir.path().into(),
    );
    let parsed = CcArgs::parse_for(&s(&["clang", "-ivfsoverlay", "vfs.json", "-c", "u.c", "-o", "u.o"]), &env).unwrap();
    assert!(parsed.refuse_reasons(&[]).is_empty(), "{:?}", parsed.refuse_reasons(&[]));
    assert_eq!(parsed.sources, [PathBuf::from("u.c")]);
    fs::write(dir.path().join("vfs.json"), r#"{"version": 0, "roots": []}"#).unwrap();
    let first = cc_vfs_overlay_digest(&parsed, "vfs.json").unwrap();
    fs::write(dir.path().join("vfs.json"), r#"{"version": 0, "roots": [{"name": "/v", "type": "directory", "contents": []}]}"#).unwrap();
    assert_ne!(cc_vfs_overlay_digest(&parsed, "vfs.json").unwrap(), first);
    for virtual_names in [r#"{"use-external-names": false, "roots": []}"#, "use-external-names: 'false'\nroots: []\n", "'use-external-names': FALSE\n"] {
        fs::write(dir.path().join("vfs.json"), virtual_names).unwrap();
        assert!(cc_vfs_overlay_digest(&parsed, "vfs.json").is_err(), "{virtual_names}");
    }
    fs::write(dir.path().join("vfs.json"), r#"{"use-external-names": true, "roots": []}"#).unwrap();
    assert!(cc_vfs_overlay_digest(&parsed, "vfs.json").is_ok());
    assert!(cc_vfs_overlay_digest(&parsed, "missing.json").is_err());
}

#[test]
fn header_probe_scanner_accepts_cxx_dollar_include_guards() {
    let probe = Some(vec![CcHeaderProbe { name: "optional.h".into(), quoted: false }]);
    let text = b"#ifndef CXXBRIDGE1_STRUCT_ffi$Item\n#define CXXBRIDGE1_STRUCT_ffi$Item\nstruct Item;\n#endif\n#define HAS(x) __has_include(x)\n#if HAS(<optional.h>)\n#endif\n";
    assert_eq!(cc_header_probes(text), probe);
    let text = "#define GUARD$A HAS\n#define HAS(x) __has_include(x)\n#if HAS(<optional.h>)\n#endif\n";
    assert_eq!(cc_header_probes(text.as_bytes()), None, "{text}");
    for text in [
        "#define GUARD$A(x) x\n#define HAS(x) __has_include(x)\n#if HAS(<optional.h>)\n#endif\n",
        "#define GUARD $A\n#define HAS(x) __has_include(x)\n#if HAS(<optional.h>)\n#endif\n",
        "#define F H$A\n#define HAS(x) __has_include(x)\n#if HAS(<optional.h>)\n#endif\n",
        "#define HAS(x) __has_include(x)\n#if GUARD$A || HAS(<optional.h>)\n#endif\n",
    ] {
        assert_eq!(cc_header_probes(text.as_bytes()), probe, "{text}");
    }
}

#[test]
fn chromium_codegen_flags_are_keyed_and_unknown_mllvm_is_refused() {
    let env = InvocationEnv::from_parts([("PATH", "/absent")], Some("/".into()), None, "/".into());
    for (first, second) in [
        (vec!["-mprefer-vector-width=512"], vec!["-mprefer-vector-width=256"]),
        (vec!["-mllvm", "-enable-ext-tsp-block-placement=1"], vec!["-mllvm", "-enable-ext-tsp-block-placement=0"]),
    ] {
        let parse = |flags: Vec<&str>| {
            let argv = [&["clang"][..], &flags, &["-c", "unit.c", "-o", "unit.o"]].concat();
            CcArgs::parse_for(&s(&argv), &env).unwrap()
        };
        let a = parse(first);
        let b = parse(second);
        assert!(a.refuse_reasons(&[]).is_empty(), "{:?}", a.refuse_reasons(&[]));
        assert!(b.refuse_reasons(&[]).is_empty(), "{:?}", b.refuse_reasons(&[]));
        assert_ne!(cc_raw_flags_for_key(&a, &[]), cc_raw_flags_for_key(&b, &[]));
    }
    let argv = s(&["clang", "-mllvm", "-vp-counters-per-site=1", "-c", "unit.c", "-o", "unit.o"]);
    let parsed = CcArgs::parse_for(&argv, &env).unwrap();
    assert!(!parsed.refuse_reasons(&[]).is_empty());
}

#[test]
fn bun_darwin_flags_preserve_the_source_and_key_codegen() {
    let env = InvocationEnv::from_parts([("PATH", "/absent")], Some("/".into()), None, "/".into());
    let parse = |flags: &[&str]| {
        let argv = [
            &["clang", "-x", "c++", "-isysroot", "/SDK/MacOSX.sdk"][..],
            flags,
            &["-c", "unit.c", "-o", "unit.o"],
        ]
        .concat();
        CcArgs::parse_for(&s(&argv), &env).unwrap()
    };
    let baseline = parse(&[]);
    assert_eq!(baseline.sources, [PathBuf::from("unit.c")]);
    for flags in [
        &["-glldb"][..],
        &["-gz=zlib"],
        &["-fno-standalone-debug"],
        &["-fno-c++-static-destructors"],
        &["-fno-builtin-malloc"],
        &["-ftls-model=initial-exec"],
        &["-ferror-limit=100"],
        &["-Qunused-arguments"],
        &["-mllvm", "-dwarf-linkage-names=Abstract"],
    ] {
        let parsed = parse(flags);
        let refusals = parsed.refuse_reasons(&[]);
        assert!(refusals.is_empty(), "{flags:?}: {refusals:?}");
        let expected: Vec<Vec<u8>> = flags.iter().map(|flag| flag.as_bytes().to_vec()).collect();
        assert_eq!(cc_raw_flags_for_key(&parsed, &[]), expected);
    }
    for flag in ["-fno-pic", "-fno-pie"] {
        let argv = s(&["clang", flag, "-c", "unit.c", "-o", "unit.o"]);
        let parsed = CcArgs::parse_for(&argv, &env).unwrap();
        let refusals = parsed.refuse_reasons(&[]);
        assert!(refusals.is_empty(), "{flag}: {refusals:?}");
        assert!(cc_flags_need_resolved_invocation(&parsed));
    }
    for flags in [
        &["-mllvm", "-dwarf-linkage-names=All"][..],
        &["-fno-builtin-unknown"],
        &["-ftls-model=unsupported"],
    ] {
        assert!(!parse(flags).refuse_reasons(&[]).is_empty(), "{flags:?}");
    }
}

#[test]
fn read_set_probe_rejection_names_line_and_directive() {
    let dir = tempfile::tempdir().unwrap();
    let header = dir.path().join("probe.h");
    fs::write(&header, "#define HAS(x) __has_include(x)\n#if HAS(HEADER)\n#endif\n").unwrap();
    let inputs = [header];
    let hasher = crate::cache_key::FileHasher::persistent(&dir.path().join("index.sqlite"));
    let contents = hasher.cc_content_hashes(&inputs).unwrap();
    let error = match cc_resolve_read_set_probes(&inputs, &contents, "", &hasher) {
        Ok(_) => panic!("opaque probe was accepted"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("probe.h:2: #if HAS(HEADER)"), "{error}");
}

#[test]
fn header_probe_scanner_chromium_platform_utils() {
    let text = br#"if (base::StartsWith(path_str, FILE_PATH_LITERAL("\\??\\"), base::CompareCase::INSENSITIVE_ASCII) ||
    base::StartsWith(path_str, FILE_PATH_LITERAL("/??/"), base::CompareCase::INSENSITIVE_ASCII) ||
"#;
    assert_eq!(cc_header_probes(text), Some(vec![]));
}

#[test]
fn header_probe_scanner_chromium_lifetime_annotations() {
    let text = br#"#define $(l) [[clang::annotate_type("lifetime", #l)]]
#if defined(__clang__) && __has_cpp_attribute(clang::annotate)
#define $lifetime_param(...) [[clang::annotate("lifetime_params", __VA_ARGS__)]]
#define $lifetime_params(...) \
  [[clang::annotate("lifetime_params", __VA_ARGS__)]]
#else
#define $lifetime_param(...)
#define $lifetime_params(...)
#endif
#define $static $(static)
"#;
    assert_eq!(cc_header_probes(text), Some(vec![]));
}

#[test]
fn header_probe_scanner_chromium_cxx_vector_ops() {
    let text = br#"#define STD_VECTOR_OPS(RUST_TYPE, CXX_TYPE)                                    \
  CXX_RS_EXPORT std::vector<CXX_TYPE> *cxxbridge1$std$vector$##RUST_TYPE##$new() noexcept {  \
    return new std::vector<CXX_TYPE>();                                        \
  }
"#;
    assert_eq!(cc_header_probes(&cc_splice_lines(text)), Some(vec![]));
    assert_eq!(cc_header_probes(text), Some(vec![]));
}

#[test]
fn header_probe_scanner_dialect_dependent_probes_refuse() {
    for text in [
        "const char *s = \"??/\"; __has_include(<x.h>)\n",
        "// hidden ??/\n#if __has_include(<x.h>)\n#endif\n",
        "??=if __has_include(<x.h>)\n#endif\n",
        "$__has_include(<x.h>)\n",
        "#define X 1$'a __has_include(<x.h>)\n",
        "#define X 1.$'a __has_include(<x.h>)\n",
        "const char *s = \"??/\" __has_include(<x.h>) \" __has_include_next(<x.h>)\n",
        "#define HAS __has_include\n#if $HAS(<x.h>)\n#endif\n",
    ] {
        assert_eq!(cc_header_probes(text.as_bytes()), None, "{text}");
    }
}

#[test]
fn header_probe_scanner_raw_string_reverts_trigraph_splices() {
    let text = br#"const char *s = R"( )??/
"
#if __has_include(<kache_absent_xyz.h>)
#endif
" )";
// ??/
#if __has_include(<kache_absent_xyz.h>)
int selected;
// ??/
#endif
"#;
    assert_eq!(cc_header_probes(text), None);
    let harmless = br#"const char *s = R"( )??/
"
#if __has_include(<hidden.h>)
#endif
" )";
#if __has_include(<a.h>)
#endif
"#;
    assert_eq!(cc_header_probes(harmless), Some(vec![CcHeaderProbe { name: "a.h".into(), quoted: false }]));
}

#[test]
fn header_probe_scanner_repairs_invalid_cached_dialect_counts() {
    for count in [0, 2, 3, 5] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("probe.h");
        fs::write(&path, format!("// {}\n#if __has_include(<a.h>)\n#endif\n", dir.path().display())).unwrap();
        let inputs = [path];
        let hasher = crate::cache_key::FileHasher::persistent(&dir.path().join("index.sqlite"));
        let contents = hasher.cc_content_hashes(&inputs).unwrap();
        let bad = CcHeaderAnalysis {
            probes: Some(CcHeaderProbeVariants { modes: (0..count).map(|_| CcHeaderProbeScan::default()).collect() }),
            timestamp: cc_timestamp_scan_record(&contents[0], false),
        };
        hasher.cc_header_scans(&inputs, CC_HEADER_SCAN_VERSION, &|_| {
            Ok((contents[0].clone(), deser_json::to_string(&bad)?))
        }).unwrap();
        let resolved = cc_resolve_read_set_probes(&inputs, &contents, "", &hasher).unwrap();
        assert_eq!(resolved.inputs[0].1, [CcHeaderProbe { name: "a.h".into(), quoted: false }]);
    }
}

#[test]
fn header_probe_scanner_dialect_dependent_cross_header_alias_names_line() {
    let dir = tempfile::tempdir().unwrap();
    let definitions = dir.path().join("definitions.h");
    let usage = dir.path().join("usage.h");
    fs::write(&definitions, "// harmless $\n#define HAS __has_include\n").unwrap();
    fs::write(&usage, "// harmless ??=\n#if $HAS(<x.h>)\n#endif\n").unwrap();
    let inputs = [definitions, usage];
    let hasher = crate::cache_key::FileHasher::persistent(&dir.path().join("index.sqlite"));
    let contents = hasher.cc_content_hashes(&inputs).unwrap();
    let error = match cc_resolve_read_set_probes(&inputs, &contents, "", &hasher) {
        Ok(_) => panic!("dialect-dependent cross-header probe was accepted"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("usage.h:2:"), "{error}");
    fs::write(&inputs[1], "// harmless ??=\nconst char *s = \"??/\" __has_include(<x.h>) \" __has_include_next(<x.h>)\n").unwrap();
    let hasher = crate::cache_key::FileHasher::persistent(&dir.path().join("index2.sqlite"));
    let contents = hasher.cc_content_hashes(&inputs).unwrap();
    let error = match cc_resolve_read_set_probes(&inputs, &contents, "", &hasher) {
        Ok(_) => panic!("dialect-dependent probe operator was accepted"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("usage.h:2:"), "{error}");
    fs::write(&inputs[1], "#define JOIN(a,b) a ??=??= b\n#if JOIN(__has_,include)(<x.h>)\n#endif\n").unwrap();
    let raw = fs::read(&inputs[1]).unwrap();
    let variants = cc_header_probe_scan(&raw).unwrap();
    let scan = variants.mode(1);
    let aliases = cc_header_probe_aliases(std::iter::once(scan));
    assert!(!cc_header_probe_pastes_are_resolved(std::iter::once(scan), &aliases).unwrap());
    let hasher = crate::cache_key::FileHasher::persistent(&dir.path().join("index3.sqlite"));
    let contents = hasher.cc_content_hashes(&inputs).unwrap();
    let error = match cc_resolve_read_set_probes(&inputs, &contents, "", &hasher) {
        Ok(_) => panic!("dialect-dependent token paste was accepted"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("usage.h:1:") && error.contains("token pasting"), "{error}");
    fs::write(&inputs[0], "#define JOIN(a,b) a ## b\n").unwrap();
    fs::write(&inputs[1], "??=if JOIN(__has_,include)(<x.h>)\n??=endif\n").unwrap();
    let hasher = crate::cache_key::FileHasher::persistent(&dir.path().join("index4.sqlite"));
    let contents = hasher.cc_content_hashes(&inputs).unwrap();
    let error = match cc_resolve_read_set_probes(&inputs, &contents, "", &hasher) {
        Ok(_) => panic!("cross-header dialect-dependent token paste was accepted"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("usage.h:1:") && error.contains("token pasting"), "{error}");
}

#[test]
fn header_probe_scanner_harmless_dialect_tokens_keep_probes() {
    let text = b"/* ??= ??( ??) ??< ??> ??' ??! ??- ??/ */\nint cost$usd;\n#if __has_include(\"a.h\") && __has_include_next(<b.h>)\n#endif\n";
    assert_eq!(cc_header_probes(text), Some(vec![
        CcHeaderProbe { name: "a.h".into(), quoted: true },
        CcHeaderProbe { name: "b.h".into(), quoted: false },
    ]));
}

#[test]
fn header_probe_scanner_replaces_trigraphs_before_splicing() {
    let (source, _) = cc_header_dialect_source(b"??=??/\n??'??(??)??!??<??>??-", true);
    assert_eq!(source, b"#^[]|{}~");
    let text = b"// comment ??/\n#if __has_include(<x.h>)\n#endif\n";
    assert_eq!(cc_header_probes(text), None);
}

#[test]
fn header_probe_scanner_chromium_non_probe_shapes() {
    let mut failures = Vec::new();
    for text in [
        "// Anonymous function name inference applies to =, ||=, &&=, and ??=.\n",
        "// ? ?. ?? ??= cannot be resolved\n",
        "// for Windows absolute symlinks, since RAR 5.1 /??/ is used.\n",
        "/*\n * ?????/2019 - Qualcomm has fixed this for Android O+ devices (API 26+)\n */\n",
        "#define STD_VECTOR_OPS(RUST_TYPE, CXX_TYPE) \\\n  void op(RUST_TYPE, CXX_TYPE);\n",
        "#define $(l) [[clang::annotate_type(\"lifetime\", #l)]]\n",
        "base::StartsWith(path_str, FILE_PATH_LITERAL(\"/path\"));\n",
    ] {
        if !matches!(cc_header_probes(&cc_splice_lines(text.as_bytes())), Some(probes) if probes.is_empty()) {
            failures.push(text);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn header_probe_scanner_chromium_preserves_real_probes() {
    for text in [
        "#if __has_include(<a.h>)\n#endif\n",
        "#if __has_include_next(<a.h>)\n#endif\n",
        "#if __has_inc\\\nlude(<a.h>)\n#endif\n",
        "#define HAS(x) __has_include_next(x)\n#if HAS(<a.h>)\n#endif\n",
    ] {
        assert_eq!(cc_header_probes(&cc_splice_lines(text.as_bytes())), Some(vec![CcHeaderProbe { name: "a.h".into(), quoted: false }]), "{text}");
    }
    for text in [
        "// comment ??/\n#if __has_include(HEADER)\n#endif\n",
        "#define $(x) __has_include(x)\n#if $(HEADER)\n#endif\n",
    ] {
        assert!(cc_header_probes(&cc_splice_lines(text.as_bytes())).is_none(), "{text}");
    }
}


#[test]
fn header_probe_scanner_trigraph_contexts() {
    let probe = Some(vec![CcHeaderProbe { name: "a.h".into(), quoted: false }]);
    for trigraph in ["??=", "??(", "??)", "??<", "??>", "??'", "??!", "??-"] {
        for text in [
            format!("// {trigraph}\n#if __has_include(<a.h>)\n"),
            format!("/* {trigraph} */ #if __has_include(<a.h>)\n"),
            format!("const char *s = \"{trigraph}\";\n#if __has_include(<a.h>)\n"),
            format!("char c = '{trigraph}';\n#if __has_include(<a.h>)\n"),
        ] {
            assert_eq!(cc_header_probes(&cc_splice_lines(text.as_bytes())), probe, "{text}");
        }
        let text = format!("{trigraph}if __has_include(<a.h>)\n");
        let expected = if matches!(trigraph, "??=" | "??'") { None } else { probe.clone() };
        assert_eq!(cc_header_probes(&cc_splice_lines(text.as_bytes())), expected, "{text}");
    }
    for text in [
        "// x ??/ text\n#if __has_include(<a.h>)\n",
        "/* x ??/ text */ #if __has_include(<a.h>)\n",
    ] {
        assert_eq!(cc_header_probes(&cc_splice_lines(text.as_bytes())), probe, "{text}");
    }
    for text in [
        "// x ??/\n#if __has_include(<a.h>)\n",
        "// x ??/ \t\r\n#if __has_include(<a.h>)\n",
        "/* *??/\n/ #if __has_include(<a.h>)\n",
        "??=if __has_include(<a.h>)\n",
    ] {
        assert_eq!(cc_header_probes(&cc_splice_lines(text.as_bytes())), None, "{text}");
    }
    for text in [
        "const char *s = \"??/\";\n#if __has_include(<a.h>)\n",
        "char c = '??/';\n#if __has_include(<a.h>)\n",
        "??/\n#if __has_include(<a.h>)\n",
    ] {
        assert_eq!(cc_header_probes(&cc_splice_lines(text.as_bytes())), probe, "{text}");
    }
}

#[test]
fn header_probe_variadic_paste_with_a_fixed_prefix_keeps_header_invalidation() {
    let temp = tempfile::tempdir().unwrap();
    let (parsed, source, include) = probing_unit(temp.path(), "#define CAT_IMPL(a,...) a ## __VA_ARGS__\n#define CAT(a,...) CAT_IMPL(a,__VA_ARGS__)\n#define ID(x) CAT(FEATURE_ID_,x)\n#define FEATURE_IS(x) ID(CURRENT) == ID(x)\n#if FEATURE_IS(arm64) && __has_include(<optional.h>)\n#endif\n");
    assert!(probed_header_moves_the_key(&parsed, &[source], &include.join("optional.h")));
    for text in [
        "#define CAT_IMPL(a,...) a##__VA_ARGS__\n#define CAT(a,...) CAT_IMPL(a,__VA_ARGS__)\n#if CAT(__has_,include)(<optional.h>)\n#endif\n",
        "#define CAT_IMPL(a,...) a##__VA_ARGS__\n#define CAT(a,...) CAT_IMPL(a,__VA_ARGS__)\n#define HAS(x) __has_include(x)\n#if CAT(H,A,S)(<optional.h>)\n#endif\n",
        "#define CAT_IMPL(a,...) a##__VA_ARGS__\n#define CAT(a,...) CAT_IMPL(a,__VA_ARGS__)\n#define PREFIX __has_\n#define CHECK(x) CAT(PREFIX,x)\n#if CHECK(include)(<optional.h>)\n#endif\n",
        "#define CAT_IMPL(a,...) a##__VA_ARGS__\n#define CAT(a,...) CAT_IMPL(a,__VA_ARGS__)\n#define CAT(a,...) OTHER(a,__VA_ARGS__)\n#define HAS(x) __has_include(x)\n#if CAT(H,AS)(<optional.h>)\n#endif\n",
    ] {
        assert_eq!(cc_header_probes(text.as_bytes()), None, "{text}");
    }
}
