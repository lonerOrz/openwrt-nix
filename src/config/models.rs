use crate::utils::error::ConfigError;
use indexmap::IndexMap;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Root {
    #[serde(default = "default_package_manager", rename = "packageManager")]
    pub package_manager: String,
    pub settings: IndexMap<String, IndexMap<String, Section>>,
    pub packages: Option<Vec<String>>,
    #[serde(rename = "packageSources")]
    pub package_sources: Option<PackageSources>,
    #[serde(rename = "sshKeys", default)]
    pub ssh_keys: Vec<String>,
    #[serde(default)]
    pub secrets: Option<SopsConfig>,
    #[serde(default, rename = "rawUci")]
    pub raw_uci: Option<Vec<String>>,
    /// Named sections to delete, as `config.section`; the guard makes it idempotent.
    #[serde(default, rename = "remove")]
    pub remove: Option<Vec<String>>,
    /// Init scripts to restart after the config is applied.
    #[serde(default, rename = "restartServices")]
    pub restart_services: Option<Vec<String>>,
    /// Secret key holding the root password; defaults to `root_password`.
    #[serde(default, rename = "rootPasswordSecret")]
    pub root_password_secret: Option<String>,
    #[serde(default, rename = "files")]
    pub files: Option<Vec<FileSpec>>,
}

/// Names only: option values hold interpolated secret plaintext.
struct SettingsDebug<'a>(&'a IndexMap<String, IndexMap<String, Section>>);

fn write_option_names<'a, I>(f: &mut std::fmt::Formatter<'_>, opts: I) -> std::fmt::Result
where
    I: Iterator<Item = &'a str>,
{
    let mut first = true;
    for opt in opts {
        if !first {
            f.write_str(", ")?;
        }
        first = false;
        f.write_str(opt)?;
    }
    Ok(())
}

impl std::fmt::Debug for SettingsDebug<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut first_config = true;
        for (config_name, sections) in self.0 {
            if !first_config {
                f.write_str(", ")?;
            }
            first_config = false;
            f.write_str(config_name)?;
            f.write_str(" { ")?;
            let mut first_section = true;
            for (section_name, section) in sections {
                if !first_section {
                    f.write_str(", ")?;
                }
                first_section = false;
                f.write_str(section_name)?;
                f.write_str(" { ")?;
                match section {
                    Section::Named(data) => {
                        write_option_names(f, data.options.keys().map(|k| k.as_str()))?;
                    }
                    Section::List(items) => {
                        write_option_names(
                            f,
                            items
                                .iter()
                                .flat_map(|item| item.options.keys().map(|k| k.as_str())),
                        )?;
                    }
                }
                f.write_str(" }")?;
            }
            f.write_str(" }")?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for Root {
    /// Redacting Debug: keys, rawUci, URLs and interpolated values must not leak.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Root")
            .field("package_manager", &self.package_manager)
            .field("settings", &SettingsDebug(&self.settings))
            .field("packages", &self.packages)
            .field(
                "package_sources",
                &self.package_sources.as_ref().map(|s| {
                    format!(
                        "<{} opkg feeds, {} apk repos, {} local packages>",
                        s.opkg_feeds.as_ref().map_or(0, |v| v.len()),
                        s.apk_repositories.as_ref().map_or(0, |v| v.len()),
                        s.local_packages.as_ref().map_or(0, |v| v.len()),
                    )
                }),
            )
            .field(
                "ssh_keys",
                &format_args!("<{} redacted>", self.ssh_keys.len()),
            )
            .field("secrets", &self.secrets.is_some())
            .field(
                "raw_uci",
                &self
                    .raw_uci
                    .as_ref()
                    .map(|r| format!("<{} redacted>", r.len())),
            )
            .field("remove", &self.remove)
            .field("restart_services", &self.restart_services)
            .field("root_password_secret", &self.root_password_secret)
            .field(
                "files",
                &self
                    .files
                    .as_ref()
                    .map(|fl| format!("<{} redacted>", fl.len())),
            )
            .finish()
    }
}

#[derive(Deserialize, Debug, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct SopsConfig {
    #[serde(default)]
    pub sops: Option<SopsFiles>,
}

#[derive(Deserialize, Debug, Default, Clone)]
#[serde(deny_unknown_fields)]
pub struct SopsFiles {
    #[serde(default)]
    pub files: Vec<String>,
}

fn default_package_manager() -> String {
    "opkg".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PkgBackend {
    Opkg,
    Apk,
}

impl TryFrom<&str> for PkgBackend {
    type Error = ConfigError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "apk" => Ok(Self::Apk),
            "opkg" => Ok(Self::Opkg),
            _ => Err(ConfigError::Validation(format!(
                "Unsupported package manager: {value}"
            ))),
        }
    }
}

/// Redacting Debug: feed URLs can embed HTTP basic credentials.
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct PackageSources {
    /// Opkg feeds, written to `/etc/opkg/customfeeds.conf` on opkg targets.
    #[serde(rename = "opkgFeeds", default)]
    pub opkg_feeds: Option<Vec<String>>,
    /// Apk repositories, written to `/etc/apk/repositories.d/customfeeds.list` on apk targets.
    #[serde(rename = "apkRepositories", default)]
    pub apk_repositories: Option<Vec<String>>,
    #[serde(rename = "localPackages", default)]
    pub local_packages: Option<Vec<String>>,
}

impl std::fmt::Debug for PackageSources {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PackageSources")
            .field(
                "opkg_feeds",
                &self.opkg_feeds.as_ref().map_or(0, |v| v.len()),
            )
            .field(
                "apk_repositories",
                &self.apk_repositories.as_ref().map_or(0, |v| v.len()),
            )
            .field(
                "local_packages",
                &self.local_packages.as_ref().map_or(0, |v| v.len()),
            )
            .finish()
    }
}

impl PackageSources {
    /// True when no source list holds an entry (Nix modules emit empty lists).
    pub fn is_empty(&self) -> bool {
        self.opkg_feeds.as_ref().is_none_or(|v| v.is_empty())
            && self.apk_repositories.as_ref().is_none_or(|v| v.is_empty())
            && self.local_packages.as_ref().is_none_or(|v| v.is_empty())
    }
}
/// Holds option values, which carry plaintext credentials after interpolation.
#[derive(Deserialize, Clone)]
pub struct SectionData {
    #[serde(rename = "_type")]
    pub section_type: String,
    #[serde(flatten)]
    pub options: IndexMap<String, Value>,
}

impl std::fmt::Debug for SectionData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SectionData")
            .field("_type", &self.section_type)
            .field("options", &self.options.keys().collect::<Vec<_>>())
            .finish()
    }
}

/// Redacting Debug: the inner options hold interpolated secret plaintext.
#[derive(Clone)]
pub enum Section {
    List(Vec<SectionData>),
    Named(SectionData),
}

impl<'de> Deserialize<'de> for Section {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Section;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a section object with `_type`, or an array of such objects")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Section, A::Error> {
                SectionData::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(Section::Named)
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, seq: A) -> Result<Section, A::Error> {
                Vec::<SectionData>::deserialize(serde::de::value::SeqAccessDeserializer::new(seq))
                    .map(Section::List)
            }
        }
        d.deserialize_any(V)
    }
}

impl std::fmt::Debug for Section {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Section::List(items) => {
                let types: Vec<&str> = items.iter().map(|i| i.section_type.as_str()).collect();
                f.debug_tuple("List").field(&types).finish()
            }
            Section::Named(data) => f.debug_tuple("Named").field(data).finish(),
        }
    }
}

/// Redacting Debug: `content` is the full file body and may be a secret.
#[derive(Deserialize, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct FileSpec {
    pub path: String,
    /// Local path read into `content` before validation; binary is base64-encoded.
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub content: FileContent,
    #[serde(default)]
    pub executable: bool,
    #[serde(default)]
    pub checksum: Option<String>,
    /// Octal, e.g. `"0600"`; [`FileOp::mode_bits`] supplies the default.
    #[serde(default)]
    pub mode: Option<String>,
}

impl std::fmt::Debug for FileSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileSpec")
            .field("path", &self.path)
            .field("source", &self.source)
            .field("content", &self.content)
            .field("executable", &self.executable)
            .field("checksum", &self.checksum)
            .field("mode", &self.mode)
            .finish()
    }
}

/// A `files` entry with its body resolved; renderable as-is.
#[derive(Clone)]
pub struct FileOp {
    pub path: String,
    pub body: FileContent,
    /// Explicit bits; the default depends on `secret_bearing`.
    pub mode: Option<u32>,
    pub executable: bool,
    pub checksum: Option<String>,
    /// Wipe `path` before writing the children of an expanded directory.
    pub replace: bool,
    /// Interpolation replaced part of the body, so the default mode is 0600.
    pub secret_bearing: bool,
}

impl FileOp {
    pub fn mode_bits(&self) -> u32 {
        self.mode.unwrap_or(if self.secret_bearing {
            0o600
        } else if self.executable {
            0o755
        } else {
            0o644
        })
    }
}

impl std::fmt::Debug for FileOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileOp")
            .field("path", &self.path)
            .field("body", &self.body)
            .field("mode", &self.mode)
            .field("executable", &self.executable)
            .field("checksum", &self.checksum)
            .field("replace", &self.replace)
            .field("secret_bearing", &self.secret_bearing)
            .finish()
    }
}

/// Redacting Debug: the payload can be secret plaintext or a key file.
#[derive(Clone, PartialEq, Eq)]
pub enum FileContent {
    Text(String),
    Base64(String),
}
impl std::fmt::Debug for FileContent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileContent::Text(s) => f
                .debug_tuple("Text")
                .field(&format_args!("<{} bytes redacted>", s.len()))
                .finish(),
            FileContent::Base64(s) => f
                .debug_tuple("Base64")
                .field(&format_args!("<{} bytes redacted>", s.len()))
                .finish(),
        }
    }
}

impl Default for FileContent {
    fn default() -> Self {
        FileContent::Text(String::new())
    }
}

impl FileContent {
    pub fn is_empty(&self) -> bool {
        match self {
            FileContent::Text(s) => s.is_empty(),
            FileContent::Base64(s) => s.is_empty(),
        }
    }
}

impl<'de> Deserialize<'de> for FileContent {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = FileContent;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a string or an object with a single `base64` key")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<FileContent, E> {
                Ok(FileContent::Text(v.to_string()))
            }

            fn visit_string<E: serde::de::Error>(self, v: String) -> Result<FileContent, E> {
                Ok(FileContent::Text(v))
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<FileContent, A::Error> {
                let mut base64: Option<String> = None;
                while let Some(key) = map.next_key::<String>()? {
                    if key != "base64" {
                        return Err(serde::de::Error::unknown_field(&key, &["base64"]));
                    }
                    if base64.is_some() {
                        return Err(serde::de::Error::duplicate_field("base64"));
                    }
                    base64 = Some(map.next_value()?);
                }
                let base64 = base64.ok_or_else(|| serde::de::Error::missing_field("base64"))?;
                Ok(FileContent::Base64(base64))
            }
        }
        d.deserialize_any(V)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkg_backend_try_from_known() {
        assert!(matches!(PkgBackend::try_from("apk"), Ok(PkgBackend::Apk)));
        assert!(matches!(PkgBackend::try_from("opkg"), Ok(PkgBackend::Opkg)));
    }

    #[test]
    fn pkg_backend_try_from_rejects_unknown() {
        let err = PkgBackend::try_from("apt").unwrap_err();
        assert!(format!("{err}").contains("Unsupported package manager: apt"));
    }

    #[test]
    fn pkg_backend_try_from_rejects_empty() {
        let err = PkgBackend::try_from("").unwrap_err();
        assert!(format!("{err}").contains("Unsupported package manager"));
    }

    #[test]
    fn root_debug_redacts_secrets() {
        let mut settings = IndexMap::new();
        let mut sec = IndexMap::new();
        sec.insert(
            "lan".to_string(),
            Section::Named(SectionData {
                section_type: "interface".into(),
                options: IndexMap::from([(
                    "password".into(),
                    Value::String("SUPER_SECRET_PASSWORD".into()),
                )]),
            }),
        );
        settings.insert("network".into(), sec);
        let root = Root {
            package_manager: "opkg".into(),
            settings,
            packages: None,
            package_sources: None,
            ssh_keys: vec!["ssh-ed25519 AAAASECRETPUBLICKEY user@host".into()],
            secrets: None,
            raw_uci: Some(vec!["uci set network.lan.key='ANOTHER_SECRET'".into()]),
            remove: None,
            restart_services: None,
            root_password_secret: None,
            files: Some(vec![FileSpec {
                path: "/etc/secret.conf".into(),
                source: None,
                content: FileContent::Text("LEAKED_FILE_BODY".into()),
                executable: false,
                checksum: None,
                mode: None,
            }]),
        };

        let dbg = format!("{root:?}");
        // Structure is visible: config, section and option names.
        assert!(dbg.contains("package_manager: \"opkg\""), "got: {dbg}");
        assert!(dbg.contains("network { lan { password } }"), "got: {dbg}");
        assert!(dbg.contains("ssh_keys: <1 redacted>"), "got: {dbg}");
        assert!(
            dbg.contains("raw_uci: Some(\"<1 redacted>\")"),
            "got: {dbg}"
        );
        assert!(dbg.contains("files: Some(\"<1 redacted>\")"), "got: {dbg}");
        assert!(
            !dbg.contains("SUPER_SECRET_PASSWORD"),
            "settings value leaked: {dbg}"
        );
        assert!(
            !dbg.contains("AAAASECRETPUBLICKEY"),
            "ssh key leaked: {dbg}"
        );
        assert!(!dbg.contains("ANOTHER_SECRET"), "rawUci leaked: {dbg}");
        assert!(
            !dbg.contains("LEAKED_FILE_BODY"),
            "file content leaked: {dbg}"
        );
    }

    #[test]
    fn inner_type_debug_redacts_secret_payloads() {
        // Root's Debug protects only the top level; a stray `dbg!(section)` must
        // not dump plaintext either, so each inner type redacts its own.
        let section = Section::Named(SectionData {
            section_type: "interface".into(),
            options: IndexMap::from([
                ("password".into(), Value::String("PLAINTEXT_PW".into())),
                ("_type".into(), Value::String("interface".into())),
            ]),
        });
        let section_dbg = format!("{section:?}");
        assert!(
            section_dbg.contains("interface"),
            "type must stay visible: {section_dbg}"
        );
        assert!(
            !section_dbg.contains("PLAINTEXT_PW"),
            "section option value leaked: {section_dbg}"
        );

        let file = FileSpec {
            path: "/etc/secret.conf".into(),
            source: None,
            content: FileContent::Text("LEAKED_BODY".into()),
            executable: true,
            checksum: Some("abc123".into()),
            mode: None,
        };
        let file_dbg = format!("{file:?}");
        assert!(
            file_dbg.contains("/etc/secret.conf"),
            "path must stay visible: {file_dbg}"
        );
        assert!(file_dbg.contains("<11 bytes redacted>"), "got: {file_dbg}");
        assert!(
            !file_dbg.contains("LEAKED_BODY"),
            "file content leaked: {file_dbg}"
        );

        let b64_payload = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=";
        let b64_dbg = format!("{:?}", FileContent::Base64(b64_payload.into()));
        assert!(
            b64_dbg.contains(&format!("<{} bytes redacted>", b64_payload.len())),
            "got: {b64_dbg}"
        );
        assert!(
            !b64_dbg.contains("QUJD"),
            "base64 payload leaked: {b64_dbg}"
        );

        let sources = PackageSources {
            opkg_feeds: Some(vec!["src/gz custom https://user:pass@host/feed".into()]),
            apk_repositories: Some(vec!["https://user:pw@repo.example/".into()]),
            local_packages: None,
        };
        let sources_dbg = format!("{sources:?}");
        assert!(sources_dbg.contains("opkg_feeds: 1"), "got: {sources_dbg}");
        assert!(
            sources_dbg.contains("apk_repositories: 1"),
            "got: {sources_dbg}"
        );
        assert!(
            !sources_dbg.contains("user:pass"),
            "feed URL credentials leaked: {sources_dbg}"
        );
    }

    #[test]
    fn rejects_unknown_top_level_key() {
        let err = serde_json::from_str::<Root>(r#"{"settings":{},"sshkeys":[]}"#).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("unknown field"), "got: {msg}");
        assert!(msg.contains("sshkeys"), "got: {msg}");
    }

    #[test]
    fn rejects_unknown_file_key() {
        let err =
            serde_json::from_str::<FileSpec>(r#"{"path":"/x","exectuable":true}"#).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("unknown field"), "got: {msg}");
        assert!(msg.contains("exectuable"), "got: {msg}");
    }

    #[test]
    fn missing_section_type_names_the_field() {
        let err =
            serde_json::from_str::<Root>(r#"{"settings":{"network":{"lan":{"proto":"static"}}}}"#)
                .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("_type"), "got: {msg}");
        assert!(!msg.contains("did not match any variant"), "got: {msg}");
    }

    #[test]
    fn typoed_section_type_is_a_missing_field() {
        let err = serde_json::from_str::<Root>(
            r#"{"settings":{"network":{"lan":{"_Type":"interface"}}}}"#,
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("_type"), "got: {msg}");
        assert!(!msg.contains("did not match any variant"), "got: {msg}");
    }

    #[test]
    fn file_content_rejects_unknown_key() {
        let err = serde_json::from_str::<FileSpec>(r#"{"path":"/x","content":{"b64":"AAAA"}}"#)
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("base64"), "got: {msg}");
    }

    #[test]
    fn file_content_base64_object() {
        let file = serde_json::from_str::<FileSpec>(r#"{"path":"/x","content":{"base64":"AAAA"}}"#)
            .unwrap();
        assert_eq!(file.content, FileContent::Base64("AAAA".into()));
    }

    #[test]
    fn file_mode_deserializes() {
        let file = serde_json::from_str::<FileSpec>(r#"{"path":"/x","mode":"0600"}"#).unwrap();
        assert_eq!(file.mode.as_deref(), Some("0600"));

        let plain = serde_json::from_str::<FileSpec>(r#"{"path":"/x"}"#).unwrap();
        assert_eq!(plain.mode, None);
    }

    #[test]
    fn file_op_mode_bits_defaults() {
        fn op(mode: Option<u32>, executable: bool, secret_bearing: bool) -> FileOp {
            FileOp {
                path: "/x".into(),
                body: FileContent::Text(String::new()),
                mode,
                executable,
                checksum: None,
                replace: false,
                secret_bearing,
            }
        }
        assert_eq!(op(Some(0o640), false, false).mode_bits(), 0o640);
        assert_eq!(op(None, false, true).mode_bits(), 0o600);
        assert_eq!(op(None, true, false).mode_bits(), 0o755);
        assert_eq!(op(None, false, false).mode_bits(), 0o644);
    }

    #[test]
    fn file_content_plain_string() {
        let file = serde_json::from_str::<FileSpec>(r#"{"path":"/x","content":"hi"}"#).unwrap();
        assert_eq!(file.content, FileContent::Text("hi".into()));
    }

    #[test]
    fn section_variants_parse() {
        let root = serde_json::from_str::<Root>(
            r#"{"settings":{"network":{
                "lan":{"_type":"interface","proto":"static"},
                "addr":[{"_type":"ip"},{"_type":"route"}]
            }}}"#,
        )
        .unwrap();
        let sections = &root.settings["network"];
        match &sections["lan"] {
            Section::Named(data) => assert_eq!(data.section_type, "interface"),
            other => panic!("expected named section, got {other:?}"),
        }
        match &sections["addr"] {
            Section::List(items) => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[1].section_type, "route");
            }
            other => panic!("expected list section, got {other:?}"),
        }
    }
}
