use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use directories::ProjectDirs;
use gpui::{
    App, BorrowAppContext as _, Global, KeyBinding, KeybindingKeystroke, Keystroke, Menu, MenuItem,
    actions,
};
use gpui_component::{
    input::{MoveToEnd, MoveToStart},
    kbd::Kbd,
};

use crate::{
    settings::{CloseSettings, OpenSettings},
    workspace::{
        CloseRoll, DecreaseFontSize, DeleteEmptySnippet, DeleteEmptySnippetWithCommand,
        FormatSnippet, IncreaseFontSize, MoveDownOrNextSnippet, MoveToNextSnippet,
        MoveToPreviousSnippet, MoveUpOrPreviousSnippet, NewRoll, NewSnippet, NextRoll,
        PreviousRoll,
    },
};

actions!(paperoll_app, [Quit]);

const EDITOR: Option<&str> = Some("SnippetEditor > Input");
const OPEN_SETTINGS_KEY: &str = "secondary-,";

#[derive(Clone, Copy)]
pub struct Shortcut {
    pub id: &'static str,
    pub label: &'static str,
    defaults: &'static [&'static str],
    context: Option<&'static str>,
    binding: fn(&str, Option<&str>) -> KeyBinding,
}

impl Shortcut {
    fn keys(self, overrides: &Overrides) -> impl Iterator<Item = &str> {
        let custom = overrides.get(self.id).map(String::as_str);
        let defaults = if custom.is_some() { &[] } else { self.defaults };
        custom.into_iter().chain(defaults.iter().copied())
    }

    pub fn hint(self, cx: &App) -> String {
        let key = self
            .keys(&cx.global::<Shortcuts>().overrides)
            .next()
            .unwrap();
        Kbd::format(&default_key(key))
    }
}

pub const NEW_PAGE: Shortcut = Shortcut {
    id: "new-page",
    label: "New page",
    defaults: &["secondary-enter"],
    context: EDITOR,
    binding: |key, context| KeyBinding::new(key, NewSnippet, context),
};
pub const FORMAT: Shortcut = Shortcut {
    id: "format-snippet",
    label: "Format snippet",
    defaults: &["alt-shift-f"],
    context: EDITOR,
    binding: |key, context| KeyBinding::new(key, FormatSnippet, context),
};
pub const NEW_ROLL: Shortcut = Shortcut {
    id: "new-roll",
    label: "New roll",
    defaults: &["secondary-t"],
    context: None,
    binding: |key, context| KeyBinding::new(key, NewRoll, context),
};
const CLOSE_ROLL: Shortcut = Shortcut {
    id: "close-roll",
    label: "Close roll",
    defaults: &["secondary-w"],
    context: None,
    binding: |key, context| KeyBinding::new(key, CloseRoll, context),
};

pub const COMMANDS: &[Shortcut] = &[
    NEW_PAGE,
    FORMAT,
    Shortcut {
        id: "previous-page",
        label: "Previous page",
        defaults: &["pageup"],
        context: EDITOR,
        binding: |key, context| KeyBinding::new(key, MoveToPreviousSnippet, context),
    },
    Shortcut {
        id: "next-page",
        label: "Next page",
        defaults: &["pagedown"],
        context: EDITOR,
        binding: |key, context| KeyBinding::new(key, MoveToNextSnippet, context),
    },
    NEW_ROLL,
    CLOSE_ROLL,
    Shortcut {
        id: "previous-roll",
        label: "Previous roll",
        defaults: &["ctrl-shift-tab"],
        context: None,
        binding: |key, context| KeyBinding::new(key, PreviousRoll, context),
    },
    Shortcut {
        id: "next-roll",
        label: "Next roll",
        defaults: &["ctrl-tab"],
        context: None,
        binding: |key, context| KeyBinding::new(key, NextRoll, context),
    },
    Shortcut {
        id: "increase-font-size",
        label: "Increase font size",
        defaults: &["secondary-=", "secondary-+"],
        context: None,
        binding: |key, context| KeyBinding::new(key, IncreaseFontSize, context),
    },
    Shortcut {
        id: "decrease-font-size",
        label: "Decrease font size",
        defaults: &["secondary--"],
        context: None,
        binding: |key, context| KeyBinding::new(key, DecreaseFontSize, context),
    },
    Shortcut {
        id: "quit",
        label: "Quit Paperoll",
        defaults: &["secondary-q"],
        context: None,
        binding: |key, context| KeyBinding::new(key, Quit, context),
    },
];

type Overrides = BTreeMap<String, String>;

pub struct Shortcuts {
    path: PathBuf,
    base: Vec<KeyBinding>,
    overrides: Overrides,
    pub load_error: Option<String>,
}

impl Global for Shortcuts {}

impl Shortcuts {
    pub fn init(cx: &mut App) {
        let path = ProjectDirs::from("com", "Lumik", "Paperoll")
            .map(|dirs| dirs.config_dir().to_path_buf())
            .unwrap_or_else(|| std::env::temp_dir().join("paperoll"))
            .join("shortcuts.json");
        Self::init_at(path, cx);
    }

    pub(super) fn init_at(path: PathBuf, cx: &mut App) {
        let mut base: Vec<_> = cx.key_bindings().borrow().bindings().cloned().collect();
        base.extend(fixed_bindings());
        let (mut overrides, load_error) = match read_overrides(&path) {
            Ok(overrides) => (overrides, None),
            Err(error) => {
                eprintln!("Couldn’t load shortcuts: {error}");
                (Overrides::new(), Some("Couldn’t load shortcuts".into()))
            }
        };
        sanitize(&mut overrides, &base);
        cx.set_global(Self {
            path,
            base,
            overrides,
            load_error,
        });
        Self::apply(cx);
    }

    pub fn is_custom(&self, shortcut: Shortcut) -> bool {
        self.overrides.contains_key(shortcut.id)
    }

    pub fn can_reset(&self) -> bool {
        !self.overrides.is_empty() || self.load_error.is_some()
    }

    pub fn record(shortcut: Shortcut, key: &Keystroke, cx: &mut App) -> Result<(), String> {
        let source = key.unparse();
        if source == default_key(shortcut.defaults[0]).unparse() {
            return Self::reset(shortcut, cx);
        }
        let parsed = parse_override(&source).ok_or("Use a modifier or a function key")?;
        let settings = cx.global::<Self>();
        if let Some(other) = conflict(shortcut, key, &settings.overrides) {
            return Err(format!("Already used by {}", other.label));
        }
        if conflicts_with_base(shortcut, key, &settings.base) {
            return Err("Already used by a built-in shortcut".into());
        }
        let mut overrides = settings.overrides.clone();
        overrides.insert(shortcut.id.to_owned(), parsed.unparse());
        Self::commit(overrides, cx)
    }

    pub fn reset(shortcut: Shortcut, cx: &mut App) -> Result<(), String> {
        let mut overrides = cx.global::<Self>().overrides.clone();
        overrides.remove(shortcut.id);
        if let Some(other) = shortcut
            .keys(&overrides)
            .find_map(|key| conflict(shortcut, &default_key(key), &overrides))
        {
            return Err(format!("Already used by {}", other.label));
        }
        Self::commit(overrides, cx)
    }

    pub fn reset_all(cx: &mut App) -> Result<(), String> {
        Self::commit(Overrides::new(), cx)
    }

    fn commit(overrides: Overrides, cx: &mut App) -> Result<(), String> {
        let settings = cx.global::<Self>();
        if settings.overrides == overrides && settings.load_error.is_none() {
            return Ok(());
        }
        if let Err(error) = save_overrides(&settings.path, &overrides) {
            eprintln!("Couldn’t save shortcuts: {error}");
            return Err("Couldn’t save shortcuts".into());
        }
        cx.update_global::<Self, _>(|settings, _| {
            settings.overrides = overrides;
            settings.load_error = None;
        });
        Self::apply(cx);
        Ok(())
    }

    fn apply(cx: &mut App) {
        let settings = cx.global::<Self>();
        let bindings = active_bindings(&settings.base, &settings.overrides);
        // GPUI appends bindings. Rebuild from the initialization snapshot so old overrides stop firing.
        cx.clear_key_bindings();
        cx.bind_keys(bindings);
        cx.set_menus([Menu {
            name: "Paperoll".into(),
            items: vec![
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::separator(),
                MenuItem::action("Quit Paperoll", Quit),
            ],
            disabled: false,
        }]);
    }
}

fn active_bindings(base: &[KeyBinding], overrides: &Overrides) -> Vec<KeyBinding> {
    base.iter()
        .cloned()
        .chain(COMMANDS.iter().flat_map(|&shortcut| {
            shortcut
                .keys(overrides)
                .map(move |key| (shortcut.binding)(key, shortcut.context))
        }))
        .collect()
}

fn fixed_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new(OPEN_SETTINGS_KEY, OpenSettings, None),
        KeyBinding::new("secondary-w", CloseSettings, Some("PaperollSettings")),
        // Empty pages are removed only when they were already empty before the keystroke.
        KeyBinding::new("backspace", DeleteEmptySnippet, Some("Input")),
        KeyBinding::new("shift-backspace", DeleteEmptySnippet, Some("Input")),
        KeyBinding::new(
            "cmd-backspace",
            DeleteEmptySnippetWithCommand,
            Some("Input"),
        ),
        KeyBinding::new("up", MoveUpOrPreviousSnippet, Some("Input")),
        KeyBinding::new("down", MoveDownOrNextSnippet, Some("Input")),
        KeyBinding::new("home", MoveToStart, Some("Input")),
        KeyBinding::new("end", MoveToEnd, Some("Input")),
        KeyBinding::new("secondary-up", MoveToStart, Some("Input")),
        KeyBinding::new("secondary-down", MoveToEnd, Some("Input")),
        KeyBinding::new("cmd-up", MoveToStart, Some("Input")),
        KeyBinding::new("cmd-down", MoveToEnd, Some("Input")),
    ]
}

fn default_key(source: &str) -> Keystroke {
    Keystroke::parse(source).expect("valid shortcut")
}

fn parse_override(source: &str) -> Option<Keystroke> {
    let key = Keystroke::parse(source).ok()?;
    let modifiers = key.modifiers;
    let function_key = key
        .key
        .strip_prefix('f')
        .and_then(|value| value.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n));
    let modified = modifiers.control || modifiers.platform || modifiers.alt;
    (!source.contains(char::is_whitespace)
        && !matches!(
            key.key.as_str(),
            "" | "shift" | "alt" | "control" | "platform" | "function"
        )
        && key.key_char.is_none()
        && (modified || function_key))
        .then_some(key)
}

fn conflicts_with_base(shortcut: Shortcut, key: &Keystroke, base: &[KeyBinding]) -> bool {
    let is_own_default = shortcut
        .defaults
        .iter()
        .any(|source| key.should_match(&KeybindingKeystroke::from_keystroke(default_key(source))));
    !is_own_default
        && base.iter().any(|binding| {
            binding
                .match_keystrokes(std::slice::from_ref(key))
                .is_some()
        })
}

fn conflict(shortcut: Shortcut, key: &Keystroke, overrides: &Overrides) -> Option<Shortcut> {
    COMMANDS.iter().copied().find(|other| {
        other.id != shortcut.id
            && other.keys(overrides).any(|source| {
                key.should_match(&KeybindingKeystroke::from_keystroke(default_key(source)))
            })
    })
}

fn sanitize(overrides: &mut Overrides, base: &[KeyBinding]) {
    overrides.retain(|id, source| {
        COMMANDS
            .iter()
            .find(|item| item.id == id)
            .is_some_and(|&shortcut| {
                parse_override(source).is_some_and(|key| !conflicts_with_base(shortcut, &key, base))
            })
    });
    // Resolve conflicts against the full map, including defaults restored by rejecting an override.
    while let Some(shortcut) = COMMANDS.iter().find(|&&shortcut| {
        overrides
            .get(shortcut.id)
            .is_some_and(|source| conflict(shortcut, &default_key(source), overrides).is_some())
    }) {
        overrides.remove(shortcut.id);
    }
}

fn read_overrides(path: &Path) -> io::Result<Overrides> {
    match fs::read(path) {
        Ok(contents) => serde_json::from_slice(&contents).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Overrides::new()),
        Err(error) => Err(error),
    }
}

fn save_overrides(path: &Path, overrides: &Overrides) -> io::Result<()> {
    let parent = path.parent().expect("settings path has a parent");
    fs::create_dir_all(parent)?;
    crate::persistence::write_atomic(path, serde_json::to_vec_pretty(overrides)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{KeyContext, Keymap};
    use gpui_component::input::Enter;

    #[test]
    fn replacement_targets_snippet_editors_and_releases_the_old_binding() {
        let enter = Enter {
            secondary: true,
            shift: false,
        };
        let base = [KeyBinding::new(
            "secondary-enter",
            enter.clone(),
            Some("Input"),
        )];
        let overrides = Overrides::from([(NEW_PAGE.id.into(), "f8".into())]);
        let map = Keymap::new(active_bindings(&base, &overrides));
        let editor = KeyContext::parse("SnippetEditor").unwrap();
        let input = KeyContext::parse("Input").unwrap();
        let editor_stack = [editor, input.clone()];
        let (new, _) = map.bindings_for_input(&[default_key("f8")], &editor_stack);
        assert!(new[0].action().partial_eq(&NewSnippet));
        let (old, _) = map.bindings_for_input(&[default_key("secondary-enter")], &editor_stack);
        assert_eq!(old.len(), 1);
        assert!(old[0].action().partial_eq(&enter));
        assert!(
            map.bindings_for_input(&[default_key("f8")], &[input])
                .0
                .is_empty()
        );
    }

    #[test]
    fn loading_drops_invalid_and_conflicting_overrides() {
        let mut overrides = Overrides::from([
            (NEW_PAGE.id.into(), "f8".into()),
            (FORMAT.id.into(), "secondary-t".into()),
            (NEW_ROLL.id.into(), "invalid chord".into()),
            (CLOSE_ROLL.id.into(), OPEN_SETTINGS_KEY.into()),
        ]);
        sanitize(&mut overrides, &fixed_bindings());
        assert_eq!(
            overrides,
            Overrides::from([(NEW_PAGE.id.into(), "f8".into())])
        );

        overrides.insert(NEW_ROLL.id.into(), "f9".into());
        overrides.insert(FORMAT.id.into(), "secondary-t".into());
        sanitize(&mut overrides, &fixed_bindings());
        assert_eq!(overrides.len(), 3, "an unassigned default can be reused");
    }
}
