use std::{
    collections::{HashMap, HashSet},
    env,
    fmt::Write,
    fs,
    io::ErrorKind,
    path::PathBuf,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::Local;
use kdl::{KdlDocument, KdlEntry, KdlError, KdlNode};

const DEFAULT_CLOCK_FORMAT: &str = "%a %d %b  %H:%M";

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    pub layout: Layout,
    pub clock_format: String,
    pub workspaces: WorkspaceLabels,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Layout {
    pub left: Vec<Entry>,
    pub middle: Vec<Entry>,
    pub right: Vec<Entry>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Entry {
    Module(Module),
    Text(String),
    Separator,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Module {
    Workspaces,
    Clock,
    Sysinfo,
    Network,
    Bluetooth,
    Systray,
    Session,
    Volume,
    Privacy,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum WorkspaceStyle {
    #[default]
    Names,
    Numbers,
    Circles,
}

#[derive(Debug, PartialEq, Eq)]
pub struct WorkspaceLabels {
    style: WorkspaceStyle,
    active_circle: String,
    inactive_circle: String,
    labels: HashMap<u8, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            layout: Layout {
                left: vec![Entry::Module(Module::Workspaces)],
                middle: vec![Entry::Module(Module::Privacy), Entry::Module(Module::Clock)],
                right: vec![
                    Entry::Module(Module::Sysinfo),
                    Entry::Module(Module::Volume),
                    Entry::Module(Module::Network),
                    Entry::Module(Module::Systray),
                    Entry::Separator,
                    Entry::Module(Module::Session),
                ],
            },
            clock_format: DEFAULT_CLOCK_FORMAT.into(),
            workspaces: WorkspaceLabels::default(),
        }
    }
}

impl Default for WorkspaceLabels {
    fn default() -> Self {
        Self {
            style: WorkspaceStyle::default(),
            active_circle: "●".into(),
            inactive_circle: "○".into(),
            labels: HashMap::new(),
        }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let config_home = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .map(|path| path.join(".config"))
            });
        let Some(path) = config_home.map(|path| path.join("rail/config.kdl")) else {
            return Ok(Self::default());
        };
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        Self::parse(&text).with_context(|| format!("parse {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let document = KdlDocument::parse_v2(text).map_err(syntax_error)?;
        let mut config = Self::default();
        let mut seen = HashSet::new();
        for node in document.nodes() {
            let name = unique(node, &mut seen)?;
            match name {
                "layout" => config.layout = Layout::parse(node)?,
                "clock" => config.clock_format = parse_clock(node)?,
                "workspaces" => config.workspaces = WorkspaceLabels::parse(node)?,
                _ => bail!("unknown config block `{name}`"),
            }
        }
        Ok(config)
    }
}

impl Layout {
    fn parse(node: &KdlNode) -> Result<Self> {
        let mut layout = Self {
            left: Vec::new(),
            middle: Vec::new(),
            right: Vec::new(),
        };
        let mut sections = HashSet::new();
        let mut modules = HashSet::new();
        for section in block(node)? {
            let name = unique(section, &mut sections)?;
            let entries = match name {
                "left" => &mut layout.left,
                "middle" => &mut layout.middle,
                "right" => &mut layout.right,
                _ => bail!("unknown layout section `{name}`"),
            };
            for entry in block(section)? {
                let entry = match entry.name().value() {
                    "module" => {
                        let name = string_argument(entry)?;
                        let module = Module::parse(name)?;
                        ensure!(modules.insert(module), "duplicate module `{name}`");
                        Entry::Module(module)
                    }
                    "text" => Entry::Text(string_argument(entry)?.into()),
                    "separator" => {
                        ensure!(
                            arguments(entry)?.is_empty(),
                            "`separator` takes no arguments"
                        );
                        Entry::Separator
                    }
                    name => bail!("unknown entry `{name}` in layout section"),
                };
                entries.push(entry);
            }
        }
        Ok(layout)
    }

    pub fn contains(&self, module: Module) -> bool {
        [&self.left, &self.middle, &self.right]
            .into_iter()
            .any(|section| section.contains(&Entry::Module(module)))
    }
}

impl Module {
    fn parse(name: &str) -> Result<Self> {
        Ok(match name {
            "workspaces" => Self::Workspaces,
            "clock" => Self::Clock,
            "sysinfo" => Self::Sysinfo,
            "network" => Self::Network,
            "bluetooth" => Self::Bluetooth,
            "systray" => Self::Systray,
            "session" => Self::Session,
            "volume" => Self::Volume,
            "privacy" => Self::Privacy,
            _ => bail!("unknown module `{name}`"),
        })
    }
}

impl WorkspaceLabels {
    fn parse(node: &KdlNode) -> Result<Self> {
        let mut labels = Self::default();
        let mut seen = HashSet::new();
        for setting in block(node)? {
            if setting.name().value() == "label" {
                let [index, text] = arguments(setting)? else {
                    bail!("`label` requires an index and a string");
                };
                let index = index
                    .value()
                    .as_integer()
                    .and_then(|index| u8::try_from(index).ok())
                    .filter(|index| *index > 0)
                    .context("workspace index must be an integer from 1 to 255")?;
                let text = string(text, setting)?;
                ensure!(
                    labels.labels.insert(index, text.into()).is_none(),
                    "duplicate label for workspace {index}"
                );
                continue;
            }
            match unique(setting, &mut seen)? {
                "style" => {
                    labels.style = match string_argument(setting)? {
                        "names" => WorkspaceStyle::Names,
                        "numbers" => WorkspaceStyle::Numbers,
                        "circles" => WorkspaceStyle::Circles,
                        style => bail!("unknown workspace style `{style}`"),
                    };
                }
                "active-circle" => labels.active_circle = string_argument(setting)?.into(),
                "inactive-circle" => labels.inactive_circle = string_argument(setting)?.into(),
                name => bail!("unknown workspace setting `{name}`"),
            }
        }
        Ok(labels)
    }

    pub fn label(&self, index: u8, name: Option<&str>, active: bool) -> String {
        if let Some(label) = self.labels.get(&index) {
            return label.clone();
        }
        match self.style {
            WorkspaceStyle::Names => name
                .filter(|name| !name.is_empty())
                .map_or_else(|| index.to_string(), |name| name.chars().take(18).collect()),
            WorkspaceStyle::Numbers => index.to_string(),
            WorkspaceStyle::Circles if active => self.active_circle.clone(),
            WorkspaceStyle::Circles => self.inactive_circle.clone(),
        }
    }
}

fn parse_clock(node: &KdlNode) -> Result<String> {
    let mut format = DEFAULT_CLOCK_FORMAT;
    let mut seen = HashSet::new();
    for setting in block(node)? {
        let name = unique(setting, &mut seen)?;
        ensure!(name == "format", "unknown clock setting `{name}`");
        format = string_argument(setting)?;
        ensure!(
            write!(&mut String::new(), "{}", Local::now().format(format)).is_ok(),
            "invalid clock format `{format}`"
        );
    }
    Ok(format.into())
}

fn syntax_error(error: KdlError) -> anyhow::Error {
    let Some(diagnostic) = error.diagnostics.first() else {
        return anyhow!("{error}");
    };
    let offset = diagnostic.span.offset().min(error.input.len());
    let line = error.input.as_bytes()[..offset]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
        + 1;
    anyhow!("KDL syntax error on line {line}: {diagnostic}")
}

fn unique<'a>(node: &'a KdlNode, seen: &mut HashSet<&'a str>) -> Result<&'a str> {
    let name = node.name().value();
    ensure!(seen.insert(name), "duplicate `{name}`");
    Ok(name)
}

fn block(node: &KdlNode) -> Result<&[KdlNode]> {
    let name = node.name().value();
    ensure!(
        node.ty().is_none() && node.entries().is_empty(),
        "expected a plain `{name}` block"
    );
    node.children()
        .map(KdlDocument::nodes)
        .with_context(|| format!("expected a `{name}` block"))
}

fn arguments(node: &KdlNode) -> Result<&[KdlEntry]> {
    let name = node.name().value();
    ensure!(
        node.children().is_none()
            && node.ty().is_none()
            && node
                .entries()
                .iter()
                .all(|entry| entry.name().is_none() && entry.ty().is_none()),
        "expected plain arguments on `{name}`"
    );
    Ok(node.entries())
}

fn string_argument(node: &KdlNode) -> Result<&str> {
    let [entry] = arguments(node)? else {
        bail!("`{}` requires one string", node.name().value());
    };
    string(entry, node)
}

fn string<'a>(entry: &'a KdlEntry, node: &KdlNode) -> Result<&'a str> {
    let name = node.name().value();
    let value = entry
        .value()
        .as_string()
        .with_context(|| format!("expected a string on `{name}`"))?;
    ensure!(!value.contains('\0'), "null character in `{name}` string");
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::{Config, Entry, Module};

    #[test]
    fn example_matches_built_in_defaults() {
        let example = Config::parse(include_str!("../config.example.kdl")).unwrap();
        assert_eq!(example, Config::default());
        assert_eq!(example.workspaces.label(1, None, true), "1");
        assert_eq!(example.workspaces.label(1, Some("Web"), true), "Web");
    }

    #[test]
    fn custom_layout_keeps_order_and_leaves_unlisted_sections_empty() {
        let config = Config::parse(
            r#"
                layout {
                    right {
                        module "bluetooth"
                        text " | "
                        module "workspaces"
                        text "<plain>"
                    }
                    left { module "session"; }
                }
                clock { format "%I:%M %p"; }
                workspaces {
                    style "circles"
                    active-circle "■"
                    inactive-circle "□"
                    label 1 "Web"
                }
            "#,
        )
        .unwrap();
        assert_eq!(config.layout.left, vec![Entry::Module(Module::Session)]);
        assert!(config.layout.middle.is_empty());
        assert_eq!(
            config.layout.right,
            vec![
                Entry::Module(Module::Bluetooth),
                Entry::Text(" | ".into()),
                Entry::Module(Module::Workspaces),
                Entry::Text("<plain>".into()),
            ]
        );
        assert!(!config.layout.contains(Module::Clock));
        assert_eq!(config.clock_format, "%I:%M %p");
        assert_eq!(config.workspaces.label(1, None, false), "Web");
        assert_eq!(config.workspaces.label(2, None, true), "■");
        assert_eq!(config.workspaces.label(2, None, false), "□");

        let numbers = Config::parse(r#"workspaces { style "numbers"; }"#).unwrap();
        assert_eq!(numbers.workspaces.label(3, Some("chat"), false), "3");
    }

    #[test]
    fn rejects_ambiguous_or_invalid_settings() {
        for (text, expected) in [
            (
                r#"layout { left { module "clock"; }; right { module "clock"; }; }"#,
                "duplicate module",
            ),
            (
                r#"layout { left { module "missing"; }; }"#,
                "unknown module",
            ),
            (r#"clock { format "%Q"; }"#, "invalid clock format"),
            (r#"clock { format "%#z"; }"#, "invalid clock format"),
            (
                r#"workspaces { label 256 "Bad"; }"#,
                "workspace index must be an integer",
            ),
            (
                r#"workspaces { label 2 "A"; label 2 "B"; }"#,
                "duplicate label",
            ),
        ] {
            let error = Config::parse(text).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}
