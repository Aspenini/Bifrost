use super::*;
use alloc::vec;

/// A fictional family with three revisions, used only by these tests.
fn family() -> ArchitectureDescriptor {
    ArchitectureDescriptor::builder("test.family")
        .revision(Revision::new("r1", &["base"]))
        .revision(Revision::new("r2", &["base", "mul"]))
        .revision(Revision::new("r3", &["base", "mul", "vector"]).option("shift-source", "vx"))
        .extension(Extension::new("base"))
        .extension(Extension::new("mul").requires("base"))
        .extension(Extension::new("vector").requires("mul").since("r3"))
        .extension(Extension::new("compact").conflicts("vector"))
        .option(OptionSpec::bool("strict-alignment", true))
        .option(OptionSpec::integer("cache-lines", 0, 64, 8))
        .option(OptionSpec::choice("shift-source", &["vx", "vy"], "vy"))
        .endianness(&[Endianness::Little, Endianness::Big])
        .address_bits(&[32, 16])
        .build()
        .unwrap()
}

#[test]
fn defaults_resolve_to_the_first_revision_and_first_permitted_values() {
    let cpu = family().resolve(&CpuConfig::new("test.family")).unwrap();
    assert_eq!(cpu.revision(), "r1");
    assert_eq!(cpu.extensions().collect::<Vec<_>>(), ["base"]);
    assert_eq!(cpu.bool_option("strict-alignment"), Some(true));
    assert_eq!(cpu.integer_option("cache-lines"), Some(8));
    assert_eq!(cpu.choice_option("shift-source"), Some("vy"));
    assert_eq!(
        (cpu.endianness(), cpu.address_bits()),
        (Endianness::Little, 32)
    );
}

#[test]
fn changes_apply_on_top_of_the_revision_defaults() {
    let config = CpuConfig::new("test.family")
        .revision("r3")
        .disable("vector")
        .enable("compact")
        .set("cache-lines", 64)
        .set("shift-source", "vx")
        .endianness(Endianness::Big)
        .address_bits(16);
    let cpu = family().resolve(&config).unwrap();
    assert!(cpu.has("mul") && cpu.has("compact") && !cpu.has("vector"));
    assert_eq!(cpu.integer_option("cache-lines"), Some(64));
    assert_eq!(cpu.choice_option("shift-source"), Some("vx"));
    assert_eq!(cpu.revision_index(), 2);
}

#[test]
fn revisions_override_option_defaults() {
    let family = family();
    let r3 = family
        .resolve(&CpuConfig::new("test.family").revision("r3"))
        .unwrap();
    assert_eq!(r3.choice_option("shift-source"), Some("vx"));
    let r2 = family
        .resolve(&CpuConfig::new("test.family").revision("r2"))
        .unwrap();
    assert_eq!(r2.choice_option("shift-source"), Some("vy"));
    // The configuration still wins over the revision.
    let config = CpuConfig::new("test.family")
        .revision("r3")
        .set("shift-source", "vy");
    assert_eq!(
        family
            .resolve(&config)
            .unwrap()
            .choice_option("shift-source"),
        Some("vy")
    );
    let bad = |revision: Revision| {
        ArchitectureDescriptor::builder("test.bad")
            .revision(revision)
            .option(OptionSpec::bool("flag", false))
            .endianness(&[Endianness::Big])
            .address_bits(&[16])
            .build()
    };
    assert!(matches!(
        bad(Revision::new("a", &[]).option("missing", true)),
        Err(DescriptorError::UnknownOption { .. })
    ));
    assert_eq!(
        bad(Revision::new("a", &[]).option("flag", 3)),
        Err(DescriptorError::InvalidDefault("flag".into()))
    );
    assert!(matches!(
        bad(Revision::new("a", &[])
            .option("flag", true)
            .option("flag", false)),
        Err(DescriptorError::Duplicate { .. })
    ));
}

#[test]
fn invalid_requests_are_reported_without_adjustment() {
    let family = family();
    let base = || CpuConfig::new("test.family");
    let cases = [
        (
            CpuConfig::new("other"),
            ConfigError::Architecture {
                expected: "test.family",
                found: "other".into(),
            },
        ),
        (
            base().revision("r9"),
            ConfigError::UnknownRevision("r9".into()),
        ),
        (
            base().enable("fpu"),
            ConfigError::UnknownExtension("fpu".into()),
        ),
        (
            base().set("speed", 3),
            ConfigError::UnknownOption("speed".into()),
        ),
        (
            base().enable("mul").disable("mul"),
            ConfigError::EnabledAndDisabled("mul".into()),
        ),
        (
            base().revision("r2").enable("vector"),
            ConfigError::ExtensionUnavailable {
                extension: "vector".into(),
                revision: "r2".into(),
                since: "r3".into(),
            },
        ),
        // Disabling a prerequisite does not silently disable its dependants.
        (
            base().revision("r2").disable("base"),
            ConfigError::MissingRequirement {
                extension: "mul".into(),
                requires: "base".into(),
            },
        ),
        (
            base().revision("r3").enable("compact"),
            ConfigError::Conflict {
                extension: "compact".into(),
                conflicts: "vector".into(),
            },
        ),
        (
            base().set("cache-lines", 65),
            ConfigError::InvalidOption {
                option: "cache-lines".into(),
                value: OptionValue::Integer(65),
            },
        ),
        (
            base().set("strict-alignment", 1),
            ConfigError::InvalidOption {
                option: "strict-alignment".into(),
                value: OptionValue::Integer(1),
            },
        ),
        (
            base().set("shift-source", "vz"),
            ConfigError::InvalidOption {
                option: "shift-source".into(),
                value: OptionValue::Choice("vz".into()),
            },
        ),
        (base().address_bits(24), ConfigError::AddressBits(24)),
    ];
    for (config, expected) in cases {
        assert_eq!(family.resolve(&config), Err(expected));
    }
}

#[test]
fn descriptors_with_contradictions_are_rejected() {
    let minimal = || {
        ArchitectureDescriptor::builder("test.bad")
            .endianness(&[Endianness::Big])
            .address_bits(&[16])
    };
    assert_eq!(minimal().build(), Err(DescriptorError::NoRevisions));
    assert_eq!(
        minimal()
            .revision(Revision::new("a", &[]))
            .address_bits(&[0])
            .build(),
        Err(DescriptorError::AddressBits(0))
    );
    assert!(matches!(
        minimal()
            .revision(Revision::new("a", &[]))
            .revision(Revision::new("a", &[]))
            .build(),
        Err(DescriptorError::Duplicate {
            kind: "revision",
            ..
        })
    ));
    assert!(matches!(
        minimal()
            .revision(Revision::new("a", &[]))
            .extension(Extension::new("x").requires("y"))
            .build(),
        Err(DescriptorError::UnknownExtension { .. })
    ));
    assert!(matches!(
        minimal()
            .revision(Revision::new("a", &[]))
            .extension(Extension::new("x").since("b"))
            .build(),
        Err(DescriptorError::UnknownRevision { .. })
    ));
    assert_eq!(
        minimal()
            .revision(Revision::new("a", &[]))
            .option(OptionSpec::integer("n", 0, 3, 4))
            .build(),
        Err(DescriptorError::InvalidDefault("n".into()))
    );
    // A revision whose defaults violate a prerequisite is rejected when the descriptor is built.
    assert!(matches!(
        minimal()
            .revision(Revision::new("a", &["x"]))
            .extension(Extension::new("x").requires("y"))
            .extension(Extension::new("y"))
            .build(),
        Err(DescriptorError::Revision { .. })
    ));
    assert!(matches!(
        minimal().revision(Revision::new("has space", &[])).build(),
        Err(DescriptorError::Name(_))
    ));
}

#[test]
fn text_form_round_trips_and_parses_comments() {
    let config = CpuConfig::new("test.family")
        .revision("r3")
        .disable("vector")
        .enable("compact")
        .set("cache-lines", 2)
        .set("strict-alignment", false)
        .set("shift-source", "vx")
        .endianness(Endianness::Big)
        .address_bits(16);
    let text = config.to_text();
    assert_eq!(CpuConfig::from_text(&text), Ok(config.clone()));
    let written = "# a comment\n\narchitecture = test.family\nrevision = r3   # trailing\n\
                   extension = -vector\nextension = +compact\noption cache-lines = 2\n\
                   option strict-alignment = false\noption shift-source = vx\n\
                   endianness = big\naddress-bits = 16\n";
    assert_eq!(CpuConfig::from_text(written), Ok(config));
}

#[test]
fn malformed_text_names_the_line() {
    let cases = [
        ("revision = r1\n", 1),
        ("architecture = a\narchitecture = b\n", 2),
        ("architecture = a\nrevision\n", 2),
        ("architecture = a\nextension = mul\n", 2),
        ("architecture = a\nextension = +é\n", 2),
        ("architecture = a\nextension = +m\nextension = +m\n", 3),
        ("architecture = a\noption x = 1\noption x = 2\n", 3),
        ("architecture = a\nendianness = middle\n", 2),
        ("architecture = a\naddress-bits = 300\n", 2),
        ("architecture = a\ncolour = red\n", 2),
        ("# nothing\n", 0),
    ];
    for (text, line) in cases {
        assert_eq!(CpuConfig::from_text(text).unwrap_err().line, line, "{text}");
    }
}

#[test]
fn fingerprints_are_stable_and_follow_every_setting() {
    let family = family();
    let cpu = family.resolve(&CpuConfig::new("test.family")).unwrap();
    // The canonical text is part of the cache contract, so its hash is pinned.
    assert_eq!(
        cpu.canonical(),
        "bifrost-cpu 1\narchitecture=test.family\nrevision=r1\nendianness=little\n\
         address-bits=32\nextension=base\noption cache-lines:int=8\n\
         option shift-source:choice=vy\noption strict-alignment:bool=true\n"
    );
    assert_eq!(cpu.fingerprint(), fnv1a(cpu.canonical().as_bytes()));
    assert_eq!(fnv1a(b""), 0xcbf2_9ce4_8422_2325);
    assert_eq!(fnv1a(b"a"), 0xaf63_dc4c_8601_ec8c);
    let variants = vec![
        CpuConfig::new("test.family").revision("r2"),
        CpuConfig::new("test.family").enable("compact"),
        CpuConfig::new("test.family").set("cache-lines", 9),
        CpuConfig::new("test.family").endianness(Endianness::Big),
        CpuConfig::new("test.family").address_bits(16),
    ];
    let mut seen = BTreeSet::from([cpu.fingerprint()]);
    for config in variants {
        assert!(seen.insert(family.resolve(&config).unwrap().fingerprint()));
    }
    // Spelling a default explicitly resolves to the same CPU.
    let explicit = CpuConfig::new("test.family")
        .set("cache-lines", 8)
        .enable("base");
    assert_eq!(
        family.resolve(&explicit).unwrap().fingerprint(),
        cpu.fingerprint()
    );
}

#[test]
fn resolved_cpus_convert_back_to_equivalent_configurations() {
    let family = family();
    let cpu = family
        .resolve(
            &CpuConfig::new("test.family")
                .revision("r3")
                .disable("vector")
                .enable("compact"),
        )
        .unwrap();
    let config = cpu.to_config(&family);
    assert_eq!(family.resolve(&config), Ok(cpu.clone()));
    let reparsed = CpuConfig::from_text(&config.to_text()).unwrap();
    assert_eq!(family.resolve(&reparsed), Ok(cpu));
}
