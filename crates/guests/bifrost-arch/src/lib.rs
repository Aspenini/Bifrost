//! Composable CPU configuration.
//!
//! An [`ArchitectureDescriptor`] states what an architecture family allows: its revisions in
//! order, optional extensions with prerequisites, conflicts and the revision that introduced
//! them, typed options with defaults, and the permitted byte orders and address widths. A
//! consumer describes the CPU it wants with a [`CpuConfig`] and resolves it once against the
//! descriptor. Resolution either produces an immutable [`ResolvedCpu`] or reports exactly
//! which request is invalid; it never enables, drops or clamps anything on the caller's behalf.
//!
//! Frontends read the resolved CPU when they are constructed and keep the answers in plain
//! fields, so decoding and lifting never consult configuration. [`ResolvedCpu::fingerprint`]
//! identifies a resolved configuration for caches, and [`CpuConfig::to_text`] and
//! [`CpuConfig::from_text`] give configurations a stable, line-based text form.
#![no_std]

extern crate alloc;

use alloc::{
    collections::{BTreeMap, BTreeSet},
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::fmt;

mod text;

pub use text::TextError;

/// Byte order of guest data accesses.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Endianness {
    Little,
    Big,
}

impl Endianness {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Little => "little",
            Self::Big => "big",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "little" => Some(Self::Little),
            "big" => Some(Self::Big),
            _ => None,
        }
    }
}

/// A value of a typed option.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum OptionValue {
    Bool(bool),
    Integer(i64),
    Choice(String),
}

impl fmt::Display for OptionValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => write!(formatter, "{value}"),
            Self::Integer(value) => write!(formatter, "{value}"),
            Self::Choice(value) => formatter.write_str(value),
        }
    }
}

impl From<bool> for OptionValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for OptionValue {
    fn from(value: i64) -> Self {
        Self::Integer(value)
    }
}

impl From<&str> for OptionValue {
    fn from(value: &str) -> Self {
        Self::Choice(value.to_string())
    }
}

/// The values an option accepts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OptionKind {
    Bool,
    /// An integer in `min..=max`.
    Integer {
        min: i64,
        max: i64,
    },
    /// One of the listed names.
    Choice(Vec<String>),
}

impl OptionKind {
    /// Interprets `value` as this kind, accepting the text spelling of a value of another kind
    /// when it names a valid choice, as configurations parsed from text do.
    fn accept(&self, value: &OptionValue) -> Option<OptionValue> {
        match (self, value) {
            (Self::Bool, OptionValue::Bool(_)) => Some(value.clone()),
            (Self::Integer { min, max }, OptionValue::Integer(number))
                if (*min..=*max).contains(number) =>
            {
                Some(value.clone())
            }
            (Self::Choice(choices), value) => {
                let text = value.to_string();
                choices.contains(&text).then_some(OptionValue::Choice(text))
            }
            _ => None,
        }
    }
}

/// A typed option and its default.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OptionSpec {
    pub name: String,
    pub kind: OptionKind,
    pub default: OptionValue,
}

impl OptionSpec {
    pub fn bool(name: impl Into<String>, default: bool) -> Self {
        Self {
            name: name.into(),
            kind: OptionKind::Bool,
            default: OptionValue::Bool(default),
        }
    }

    pub fn integer(name: impl Into<String>, min: i64, max: i64, default: i64) -> Self {
        Self {
            name: name.into(),
            kind: OptionKind::Integer { min, max },
            default: OptionValue::Integer(default),
        }
    }

    pub fn choice(name: impl Into<String>, choices: &[&str], default: &str) -> Self {
        Self {
            name: name.into(),
            kind: OptionKind::Choice(choices.iter().map(|choice| choice.to_string()).collect()),
            default: OptionValue::Choice(default.to_string()),
        }
    }
}

/// An optional extension of an architecture family.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Extension {
    pub name: String,
    /// Extensions that must also be enabled.
    pub requires: Vec<String>,
    /// Extensions that cannot be enabled together with this one.
    pub conflicts: Vec<String>,
    /// The first revision that provides the extension, or every revision when `None`.
    pub since: Option<String>,
}

impl Extension {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            requires: Vec::new(),
            conflicts: Vec::new(),
            since: None,
        }
    }

    #[must_use]
    pub fn requires(mut self, extension: impl Into<String>) -> Self {
        self.requires.push(extension.into());
        self
    }

    #[must_use]
    pub fn conflicts(mut self, extension: impl Into<String>) -> Self {
        self.conflicts.push(extension.into());
        self
    }

    #[must_use]
    pub fn since(mut self, revision: impl Into<String>) -> Self {
        self.since = Some(revision.into());
        self
    }
}

/// A revision of an architecture family, the extensions it enables by default, and the
/// option defaults that differ from the descriptor's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Revision {
    pub name: String,
    pub extensions: Vec<String>,
    pub options: Vec<(String, OptionValue)>,
}

impl Revision {
    pub fn new(name: impl Into<String>, extensions: &[&str]) -> Self {
        Self {
            name: name.into(),
            extensions: extensions.iter().map(|name| name.to_string()).collect(),
            options: Vec::new(),
        }
    }

    /// Overrides an option's default for this revision, such as a behaviour that changed
    /// between hardware generations.
    #[must_use]
    pub fn option(mut self, name: impl Into<String>, value: impl Into<OptionValue>) -> Self {
        self.options.push((name.into(), value.into()));
        self
    }
}

/// What an architecture family allows. Build one with [`ArchitectureDescriptor::builder`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchitectureDescriptor {
    id: &'static str,
    revisions: Vec<Revision>,
    extensions: Vec<Extension>,
    options: Vec<OptionSpec>,
    endianness: Vec<Endianness>,
    address_bits: Vec<u8>,
}

/// Collects the parts of a descriptor and validates them together.
#[derive(Clone, Debug)]
pub struct DescriptorBuilder {
    descriptor: ArchitectureDescriptor,
}

impl DescriptorBuilder {
    /// Adds a revision. Revisions are ordered oldest first, and the first is the default.
    #[must_use]
    pub fn revision(mut self, revision: Revision) -> Self {
        self.descriptor.revisions.push(revision);
        self
    }

    #[must_use]
    pub fn extension(mut self, extension: Extension) -> Self {
        self.descriptor.extensions.push(extension);
        self
    }

    #[must_use]
    pub fn option(mut self, option: OptionSpec) -> Self {
        self.descriptor.options.push(option);
        self
    }

    /// Sets the permitted byte orders. The first is the default.
    #[must_use]
    pub fn endianness(mut self, allowed: &[Endianness]) -> Self {
        self.descriptor.endianness = allowed.to_vec();
        self
    }

    /// Sets the permitted guest address widths. The first is the default.
    #[must_use]
    pub fn address_bits(mut self, allowed: &[u8]) -> Self {
        self.descriptor.address_bits = allowed.to_vec();
        self
    }

    pub fn build(self) -> Result<ArchitectureDescriptor, DescriptorError> {
        let descriptor = self.descriptor;
        descriptor.validate()?;
        Ok(descriptor)
    }
}

/// A descriptor whose parts contradict each other.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DescriptorError {
    NoRevisions,
    NoEndianness,
    NoAddressBits,
    AddressBits(u8),
    Duplicate {
        kind: &'static str,
        name: String,
    },
    UnknownExtension {
        referenced_by: String,
        name: String,
    },
    UnknownRevision {
        referenced_by: String,
        name: String,
    },
    UnknownOption {
        referenced_by: String,
        name: String,
    },
    /// A revision enables an extension that is unavailable or inconsistent at that revision.
    Revision {
        revision: String,
        error: ConfigError,
    },
    InvalidDefault(String),
    Name(String),
}

impl fmt::Display for DescriptorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRevisions => formatter.write_str("an architecture needs at least one revision"),
            Self::NoEndianness => formatter.write_str("an architecture needs a byte order"),
            Self::NoAddressBits => formatter.write_str("an architecture needs an address width"),
            Self::AddressBits(bits) => write!(formatter, "address width {bits} is not 1 to 64"),
            Self::Duplicate { kind, name } => write!(formatter, "duplicate {kind} `{name}`"),
            Self::UnknownExtension {
                referenced_by,
                name,
            } => write!(
                formatter,
                "`{referenced_by}` names unknown extension `{name}`"
            ),
            Self::UnknownRevision {
                referenced_by,
                name,
            } => write!(
                formatter,
                "`{referenced_by}` names unknown revision `{name}`"
            ),
            Self::UnknownOption {
                referenced_by,
                name,
            } => write!(formatter, "`{referenced_by}` names unknown option `{name}`"),
            Self::Revision { revision, error } => {
                write!(
                    formatter,
                    "revision `{revision}` defaults are invalid: {error}"
                )
            }
            Self::InvalidDefault(name) => {
                write!(formatter, "option `{name}` has a default outside its kind")
            }
            Self::Name(name) => write!(
                formatter,
                "`{name}` is not a name of ASCII letters, digits, `.`, `_` and `-`"
            ),
        }
    }
}

impl core::error::Error for DescriptorError {}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

impl ArchitectureDescriptor {
    pub fn builder(id: &'static str) -> DescriptorBuilder {
        DescriptorBuilder {
            descriptor: Self {
                id,
                revisions: Vec::new(),
                extensions: Vec::new(),
                options: Vec::new(),
                endianness: Vec::new(),
                address_bits: Vec::new(),
            },
        }
    }

    pub const fn id(&self) -> &'static str {
        self.id
    }

    pub fn revisions(&self) -> &[Revision] {
        &self.revisions
    }

    pub fn extensions(&self) -> &[Extension] {
        &self.extensions
    }

    pub fn options(&self) -> &[OptionSpec] {
        &self.options
    }

    pub fn endianness(&self) -> &[Endianness] {
        &self.endianness
    }

    pub fn address_bits(&self) -> &[u8] {
        &self.address_bits
    }

    pub fn extension(&self, name: &str) -> Option<&Extension> {
        self.extensions
            .iter()
            .find(|extension| extension.name == name)
    }

    pub fn option(&self, name: &str) -> Option<&OptionSpec> {
        self.options.iter().find(|option| option.name == name)
    }

    fn revision_index(&self, name: &str) -> Option<usize> {
        self.revisions
            .iter()
            .position(|revision| revision.name == name)
    }

    /// A configuration of the default revision with no changes.
    pub fn default_config(&self) -> CpuConfig {
        CpuConfig::new(self.id)
    }

    fn validate(&self) -> Result<(), DescriptorError> {
        if self.revisions.is_empty() {
            return Err(DescriptorError::NoRevisions);
        }
        if self.endianness.is_empty() {
            return Err(DescriptorError::NoEndianness);
        }
        if self.address_bits.is_empty() {
            return Err(DescriptorError::NoAddressBits);
        }
        if let Some(&bits) = self
            .address_bits
            .iter()
            .find(|&&bits| !(1..=64).contains(&bits))
        {
            return Err(DescriptorError::AddressBits(bits));
        }
        if !valid_name(self.id) {
            return Err(DescriptorError::Name(self.id.to_string()));
        }
        unique("revision", self.revisions.iter().map(|r| r.name.as_str()))?;
        unique("extension", self.extensions.iter().map(|e| e.name.as_str()))?;
        unique("option", self.options.iter().map(|o| o.name.as_str()))?;
        for extension in &self.extensions {
            for name in extension.requires.iter().chain(&extension.conflicts) {
                if self.extension(name).is_none() {
                    return Err(DescriptorError::UnknownExtension {
                        referenced_by: extension.name.clone(),
                        name: name.clone(),
                    });
                }
            }
            if let Some(since) = &extension.since
                && self.revision_index(since).is_none()
            {
                return Err(DescriptorError::UnknownRevision {
                    referenced_by: extension.name.clone(),
                    name: since.clone(),
                });
            }
        }
        for option in &self.options {
            if option.kind.accept(&option.default).as_ref() != Some(&option.default) {
                return Err(DescriptorError::InvalidDefault(option.name.clone()));
            }
        }
        for revision in &self.revisions {
            for name in &revision.extensions {
                if self.extension(name).is_none() {
                    return Err(DescriptorError::UnknownExtension {
                        referenced_by: revision.name.clone(),
                        name: name.clone(),
                    });
                }
            }
            for (name, value) in &revision.options {
                let option = self
                    .option(name)
                    .ok_or_else(|| DescriptorError::UnknownOption {
                        referenced_by: revision.name.clone(),
                        name: name.clone(),
                    })?;
                if option.kind.accept(value).as_ref() != Some(value) {
                    return Err(DescriptorError::InvalidDefault(name.clone()));
                }
            }
            unique(
                "revision option",
                revision.options.iter().map(|(name, _)| name.as_str()),
            )?;
            let config = CpuConfig::new(self.id).revision(revision.name.clone());
            self.resolve(&config)
                .map_err(|error| DescriptorError::Revision {
                    revision: revision.name.clone(),
                    error,
                })?;
        }
        Ok(())
    }

    /// Resolves `config` against this descriptor. Every request in the configuration must be
    /// valid as written: unknown names, extensions missing a prerequisite, conflicting
    /// extensions, extensions newer than the revision, and out-of-range options are errors.
    pub fn resolve(&self, config: &CpuConfig) -> Result<ResolvedCpu, ConfigError> {
        if config.architecture != self.id {
            return Err(ConfigError::Architecture {
                expected: self.id,
                found: config.architecture.clone(),
            });
        }
        let revision = match &config.revision {
            Some(name) => self
                .revision_index(name)
                .ok_or_else(|| ConfigError::UnknownRevision(name.clone()))?,
            None => 0,
        };
        for name in config.enable.iter().chain(&config.disable) {
            if self.extension(name).is_none() {
                return Err(ConfigError::UnknownExtension(name.clone()));
            }
        }
        if let Some(name) = config.enable.intersection(&config.disable).next() {
            return Err(ConfigError::EnabledAndDisabled(name.clone()));
        }
        let mut extensions: BTreeSet<String> = self.revisions[revision]
            .extensions
            .iter()
            .chain(&config.enable)
            .cloned()
            .collect();
        for name in &config.disable {
            extensions.remove(name);
        }
        for name in &extensions {
            let extension = self.extension(name).expect("extension names were checked");
            if let Some(since) = &extension.since {
                let since_index = self.revision_index(since).expect("descriptor is valid");
                if revision < since_index {
                    return Err(ConfigError::ExtensionUnavailable {
                        extension: name.clone(),
                        revision: self.revisions[revision].name.clone(),
                        since: since.clone(),
                    });
                }
            }
            if let Some(missing) = extension
                .requires
                .iter()
                .find(|required| !extensions.contains(*required))
            {
                return Err(ConfigError::MissingRequirement {
                    extension: name.clone(),
                    requires: missing.clone(),
                });
            }
            if let Some(other) = extension
                .conflicts
                .iter()
                .find(|other| extensions.contains(*other))
            {
                return Err(ConfigError::Conflict {
                    extension: name.clone(),
                    conflicts: other.clone(),
                });
            }
        }
        let mut options = BTreeMap::new();
        for option in &self.options {
            options.insert(option.name.clone(), option.default.clone());
        }
        for (name, value) in &self.revisions[revision].options {
            options.insert(name.clone(), value.clone());
        }
        for (name, value) in &config.options {
            let option = self
                .option(name)
                .ok_or_else(|| ConfigError::UnknownOption(name.clone()))?;
            let value = option
                .kind
                .accept(value)
                .ok_or_else(|| ConfigError::InvalidOption {
                    option: name.clone(),
                    value: value.clone(),
                })?;
            options.insert(name.clone(), value);
        }
        let endianness = match config.endianness {
            Some(order) if !self.endianness.contains(&order) => {
                return Err(ConfigError::Endianness(order));
            }
            Some(order) => order,
            None => self.endianness[0],
        };
        let address_bits = match config.address_bits {
            Some(bits) if !self.address_bits.contains(&bits) => {
                return Err(ConfigError::AddressBits(bits));
            }
            Some(bits) => bits,
            None => self.address_bits[0],
        };
        Ok(ResolvedCpu {
            architecture: self.id,
            revision: self.revisions[revision].name.clone(),
            revision_index: revision,
            extensions,
            options,
            endianness,
            address_bits,
        })
    }
}

fn unique<'a>(
    kind: &'static str,
    names: impl Iterator<Item = &'a str>,
) -> Result<(), DescriptorError> {
    let mut seen = BTreeSet::new();
    for name in names {
        if !valid_name(name) {
            return Err(DescriptorError::Name(name.to_string()));
        }
        if !seen.insert(name) {
            return Err(DescriptorError::Duplicate {
                kind,
                name: name.to_string(),
            });
        }
    }
    Ok(())
}

/// The CPU a consumer asks for, relative to a revision's defaults.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CpuConfig {
    architecture: String,
    revision: Option<String>,
    enable: BTreeSet<String>,
    disable: BTreeSet<String>,
    options: BTreeMap<String, OptionValue>,
    endianness: Option<Endianness>,
    address_bits: Option<u8>,
}

impl CpuConfig {
    /// The default revision of `architecture` with no changes.
    pub fn new(architecture: impl Into<String>) -> Self {
        Self {
            architecture: architecture.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn revision(mut self, revision: impl Into<String>) -> Self {
        self.revision = Some(revision.into());
        self
    }

    /// Requests an extension in addition to the revision's defaults.
    #[must_use]
    pub fn enable(mut self, extension: impl Into<String>) -> Self {
        self.enable.insert(extension.into());
        self
    }

    /// Removes an extension that the revision enables by default.
    #[must_use]
    pub fn disable(mut self, extension: impl Into<String>) -> Self {
        self.disable.insert(extension.into());
        self
    }

    #[must_use]
    pub fn set(mut self, option: impl Into<String>, value: impl Into<OptionValue>) -> Self {
        self.options.insert(option.into(), value.into());
        self
    }

    #[must_use]
    pub fn endianness(mut self, order: Endianness) -> Self {
        self.endianness = Some(order);
        self
    }

    #[must_use]
    pub fn address_bits(mut self, bits: u8) -> Self {
        self.address_bits = Some(bits);
        self
    }

    pub fn architecture(&self) -> &str {
        &self.architecture
    }

    /// The configuration in its text form, one setting per line. See [`CpuConfig::from_text`].
    pub fn to_text(&self) -> String {
        text::write(self)
    }

    /// Parses the text form:
    ///
    /// ```text
    /// # Comments and blank lines are ignored.
    /// architecture = chip8
    /// revision = schip-1.1
    /// extension = +hires
    /// extension = -scroll
    /// option shift-source = vx
    /// endianness = big
    /// address-bits = 16
    /// ```
    ///
    /// `architecture` comes first and appears once. The other settings may appear once each,
    /// except `extension` and distinct `option` lines.
    pub fn from_text(source: &str) -> Result<Self, TextError> {
        text::parse(source)
    }
}

/// A configuration that the descriptor does not allow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigError {
    Architecture {
        expected: &'static str,
        found: String,
    },
    UnknownRevision(String),
    UnknownExtension(String),
    UnknownOption(String),
    EnabledAndDisabled(String),
    ExtensionUnavailable {
        extension: String,
        revision: String,
        since: String,
    },
    MissingRequirement {
        extension: String,
        requires: String,
    },
    Conflict {
        extension: String,
        conflicts: String,
    },
    InvalidOption {
        option: String,
        value: OptionValue,
    },
    Endianness(Endianness),
    AddressBits(u8),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Architecture { expected, found } => {
                write!(
                    formatter,
                    "configuration is for `{found}`, not `{expected}`"
                )
            }
            Self::UnknownRevision(name) => write!(formatter, "unknown revision `{name}`"),
            Self::UnknownExtension(name) => write!(formatter, "unknown extension `{name}`"),
            Self::UnknownOption(name) => write!(formatter, "unknown option `{name}`"),
            Self::EnabledAndDisabled(name) => {
                write!(formatter, "extension `{name}` is both enabled and disabled")
            }
            Self::ExtensionUnavailable {
                extension,
                revision,
                since,
            } => write!(
                formatter,
                "extension `{extension}` needs revision `{since}` or later, not `{revision}`"
            ),
            Self::MissingRequirement {
                extension,
                requires,
            } => write!(formatter, "extension `{extension}` requires `{requires}`"),
            Self::Conflict {
                extension,
                conflicts,
            } => write!(
                formatter,
                "extension `{extension}` conflicts with `{conflicts}`"
            ),
            Self::InvalidOption { option, value } => {
                write!(formatter, "option `{option}` does not accept `{value}`")
            }
            Self::Endianness(order) => {
                write!(formatter, "byte order `{}` is not permitted", order.name())
            }
            Self::AddressBits(bits) => write!(formatter, "address width {bits} is not permitted"),
        }
    }
}

impl core::error::Error for ConfigError {}

/// A validated CPU configuration with every setting explicit.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ResolvedCpu {
    architecture: &'static str,
    revision: String,
    revision_index: usize,
    extensions: BTreeSet<String>,
    options: BTreeMap<String, OptionValue>,
    endianness: Endianness,
    address_bits: u8,
}

impl ResolvedCpu {
    pub const fn architecture(&self) -> &'static str {
        self.architecture
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// The position of the revision in the descriptor, oldest first.
    pub const fn revision_index(&self) -> usize {
        self.revision_index
    }

    pub fn has(&self, extension: &str) -> bool {
        self.extensions.contains(extension)
    }

    pub fn extensions(&self) -> impl Iterator<Item = &str> {
        self.extensions.iter().map(String::as_str)
    }

    pub fn option(&self, name: &str) -> Option<&OptionValue> {
        self.options.get(name)
    }

    /// The value of a boolean option, or `None` when the option is absent or not boolean.
    pub fn bool_option(&self, name: &str) -> Option<bool> {
        match self.options.get(name)? {
            OptionValue::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn integer_option(&self, name: &str) -> Option<i64> {
        match self.options.get(name)? {
            OptionValue::Integer(value) => Some(*value),
            _ => None,
        }
    }

    pub fn choice_option(&self, name: &str) -> Option<&str> {
        match self.options.get(name)? {
            OptionValue::Choice(value) => Some(value),
            _ => None,
        }
    }

    pub const fn endianness(&self) -> Endianness {
        self.endianness
    }

    pub const fn address_bits(&self) -> u8 {
        self.address_bits
    }

    /// The configuration with every extension and option written out, which resolves to the
    /// same CPU under any later descriptor that keeps these names and defaults.
    pub fn to_config(&self, descriptor: &ArchitectureDescriptor) -> CpuConfig {
        let defaults: BTreeSet<&String> = descriptor
            .revisions
            .get(self.revision_index)
            .map(|revision| revision.extensions.iter().collect())
            .unwrap_or_default();
        let mut config = CpuConfig::new(self.architecture)
            .revision(self.revision.clone())
            .endianness(self.endianness)
            .address_bits(self.address_bits);
        for extension in descriptor
            .extensions
            .iter()
            .map(|extension| &extension.name)
        {
            match (
                self.extensions.contains(extension),
                defaults.contains(extension),
            ) {
                (true, false) => config = config.enable(extension.clone()),
                (false, true) => config = config.disable(extension.clone()),
                _ => {}
            }
        }
        for (name, value) in &self.options {
            config = config.set(name.clone(), value.clone());
        }
        config
    }

    /// The canonical description that [`ResolvedCpu::fingerprint`] hashes.
    pub fn canonical(&self) -> String {
        let mut out = format!(
            "bifrost-cpu 1\narchitecture={}\nrevision={}\nendianness={}\naddress-bits={}\n",
            self.architecture,
            self.revision,
            self.endianness.name(),
            self.address_bits
        );
        for extension in &self.extensions {
            out.push_str("extension=");
            out.push_str(extension);
            out.push('\n');
        }
        for (name, value) in &self.options {
            let kind = match value {
                OptionValue::Bool(_) => "bool",
                OptionValue::Integer(_) => "int",
                OptionValue::Choice(_) => "choice",
            };
            out.push_str(&format!("option {name}:{kind}={value}\n"));
        }
        out
    }

    /// A 64-bit FNV-1a hash of [`ResolvedCpu::canonical`]. It is the same on every host and
    /// run, so caches may store it.
    pub fn fingerprint(&self) -> u64 {
        fnv1a(self.canonical().as_bytes())
    }
}

/// 64-bit FNV-1a.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests;
