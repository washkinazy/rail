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
    pub separator: Option<String>,
    icons: bool,
    modules: HashMap<Module, ModuleOptions>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ModuleOptions {
    icons: Option<bool>,
    on_click: Option<ClickAction>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ClickAction {
    Command(Vec<String>),
    Disabled,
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
            separator: None,
            icons: false,
            modules: HashMap::new(),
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
                "separator" => config.separator = Some(string_argument(node)?.into()),
                "icons" => config.icons = bool_argument(node)?,
                "modules" => config.modules = parse_modules(node)?,
                _ => bail!("unknown config setting `{name}`"),
            }
        }
        Ok(config)
    }

    pub fn icons_for(&self, module: Module) -> bool {
        module.has_options()
            && self
                .modules
                .get(&module)
                .and_then(|options| options.icons)
                .unwrap_or(self.icons)
    }

    pub fn on_click(&self, module: Module) -> Option<&ClickAction> {
        self.modules.get(&module)?.on_click.as_ref()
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

    fn has_options(self) -> bool {
        matches!(
            self,
            Self::Sysinfo | Self::Volume | Self::Network | Self::Bluetooth | Self::Session
        )
    }
}

fn parse_modules(node: &KdlNode) -> Result<HashMap<Module, ModuleOptions>> {
    let mut modules = HashMap::new();
    let mut seen = HashSet::new();
    for module_node in block(node)? {
        let name = unique(module_node, &mut seen)?;
        let module = Module::parse(name)?;
        ensure!(module.has_options(), "module `{name}` has no settings");
        modules.insert(module, ModuleOptions::parse(module_node)?);
    }
    Ok(modules)
}

impl ModuleOptions {
    fn parse(node: &KdlNode) -> Result<Self> {
        let mut options = Self::default();
        let mut seen = HashSet::new();
        for setting in block(node)? {
            let name = unique(setting, &mut seen)?;
            match name {
                "icons" => options.icons = Some(bool_argument(setting)?),
                "on-click" => options.on_click = Some(parse_click_action(setting)?),
                _ => bail!("unknown module setting `{name}`"),
            }
        }
        Ok(options)
    }
}

fn parse_click_action(node: &KdlNode) -> Result<ClickAction> {
    let entries = arguments(node)?;
    if matches!(entries, [entry] if entry.value().is_null()) {
        return Ok(ClickAction::Disabled);
    }
    let args = entries
        .iter()
        .map(|entry| string(entry, node).map(str::to_owned))
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        args.first()
            .is_some_and(|program| !program.trim().is_empty()),
        "`on-click` requires a nonblank executable or #null"
    );
    Ok(ClickAction::Command(args))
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

    pub fn custom_label(&self, index: usize) -> Option<&str> {
        u8::try_from(index)
            .ok()
            .and_then(|index| self.labels.get(&index))
            .map(String::as_str)
    }

    pub fn label(&self, index: usize, name: Option<&str>, active: bool) -> String {
        if let Some(label) = self.custom_label(index) {
            return label.into();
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

fn bool_argument(node: &KdlNode) -> Result<bool> {
    let name = node.name().value();
    let [entry] = arguments(node)? else {
        bail!("`{name}` requires one boolean (#true or #false)");
    };
    entry
        .value()
        .as_bool()
        .with_context(|| format!("`{name}` requires one boolean (#true or #false)"))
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
    use super::{ClickAction, Config, Entry, Module};

    #[test]
    fn example_matches_built_in_defaults() {
        let example = Config::parse(include_str!("../config.example.kdl")).unwrap();
        assert_eq!(example, Config::default());
        assert_eq!(example.workspaces.label(1, None, true), "1");
        assert_eq!(example.workspaces.label(1, Some("Web"), true), "Web");
        assert!(!example.icons_for(Module::Session));
        assert_eq!(example.on_click(Module::Session), None);
        assert_eq!(example.separator, None);
    }

    #[test]
    fn sets_reusable_separator_and_module_overrides() {
        let config = Config::parse(
            r#"
                separator " │ "
                icons #true
                layout { right { separator; text "<literal>"; separator; module "session"; }; }
                modules {
                    session { on-click "~/bin/my menu" "an argument" ""; }
                    network { icons #false; on-click #null; }
                }
            "#,
        )
        .unwrap();

        assert_eq!(config.separator.as_deref(), Some(" │ "));
        assert_eq!(
            config.layout.right,
            vec![
                Entry::Separator,
                Entry::Text("<literal>".into()),
                Entry::Separator,
                Entry::Module(Module::Session),
            ]
        );
        assert!(config.icons_for(Module::Session));
        assert!(!config.icons_for(Module::Network));
        assert!(!config.icons_for(Module::Workspaces));
        assert_eq!(
            config.on_click(Module::Session),
            Some(&ClickAction::Command(vec![
                "~/bin/my menu".into(),
                "an argument".into(),
                String::new(),
            ]))
        );
        assert_eq!(
            config.on_click(Module::Network),
            Some(&ClickAction::Disabled)
        );
        assert_eq!(config.on_click(Module::Volume), None);

        let individual = Config::parse("modules { bluetooth { icons #true; }; }").unwrap();
        assert!(individual.icons_for(Module::Bluetooth));
        assert!(!individual.icons_for(Module::Volume));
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
            ("icons 1", "requires one boolean"),
            ("separator \"|\"\nseparator \"·\"", "duplicate `separator`"),
            ("modules { clock { icons #true; }; }", "has no settings"),
            ("modules { session {}; session {}; }", "duplicate `session`"),
            ("modules { session { on-click; }; }", "nonblank executable"),
            (
                r#"modules { session { on-click " "; }; }"#,
                "nonblank executable",
            ),
            (
                r#"modules { session { on-click "cmd" #null; }; }"#,
                "expected a string",
            ),
        ] {
            let error = Config::parse(text).unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}
