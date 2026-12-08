use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Maximum number of distinct key chords a single command may bind simultaneously.
pub const SHORTCUT_MAX_BINDINGS_PER_COMMAND: usize = 4;

/// Maximum number of per-command override entries accepted from `config.toml`.
pub const SHORTCUT_MAX_OVERRIDE_ENTRIES: usize = 256;

/// Persisted global shortcut preferences and per-command custom keybindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShortcutSettings {
    /// Global switch controlling whether Weftleaf application shortcuts are active.
    /// Defaults to `true`.
    pub enabled: bool,
    /// Per-command user overrides (`command_id -> canonical keystroke strings`).
    ///
    /// - Absent entry: command uses its built-in default bindings.
    /// - Present empty `Vec`: command is explicitly unbound even if it has built-in defaults.
    /// - Present non-empty `Vec`: command uses these exact canonical keystrokes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overrides: BTreeMap<String, Vec<String>>,
}

impl Default for ShortcutSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            overrides: BTreeMap::new(),
        }
    }
}

impl ShortcutSettings {
    /// Normalizes all override entries so hand-edited `config.toml` files cannot inject
    /// malformed keystrokes, unbounded lists, or duplicate chords.
    pub fn sanitize(&mut self) {
        let mut cleaned = BTreeMap::new();
        for (raw_id, raw_bindings) in std::mem::take(&mut self.overrides) {
            if cleaned.len() >= SHORTCUT_MAX_OVERRIDE_ENTRIES {
                break;
            }
            let id = raw_id.trim();
            if id.is_empty()
                || id.len() > 64
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                continue;
            }
            let normalized = normalize_binding_list(raw_bindings);
            cleaned.insert(id.to_string(), normalized);
        }
        self.overrides = cleaned;
    }

    /// Returns the effective list of canonical keystrokes for `command_id`.
    pub fn effective_bindings(&self, command_id: &str, defaults: &[&str]) -> Vec<String> {
        if let Some(custom) = self.overrides.get(command_id) {
            return custom.clone();
        }
        defaults
            .iter()
            .filter_map(|raw| canonicalize_keystroke(raw))
            .collect()
    }

    /// Returns whether `command_id` currently differs from its built-in default bindings.
    pub fn is_customized(&self, command_id: &str, defaults: &[&str]) -> bool {
        let Some(custom) = self.overrides.get(command_id) else {
            return false;
        };
        let default_list: Vec<String> = defaults
            .iter()
            .filter_map(|raw| canonicalize_keystroke(raw))
            .collect();
        custom != &default_list
    }

    /// Replaces the effective bindings for `command_id`.
    /// Automatically drops the override entry if it matches `defaults`.
    pub fn set_command_bindings(
        &mut self,
        command_id: &str,
        defaults: &[&str],
        bindings: Vec<String>,
    ) {
        let normalized = normalize_binding_list(bindings);
        let default_list: Vec<String> = defaults
            .iter()
            .filter_map(|raw| canonicalize_keystroke(raw))
            .collect();
        if normalized == default_list {
            self.overrides.remove(command_id);
        } else {
            self.overrides.insert(command_id.to_string(), normalized);
        }
    }

    /// Appends one canonical keystroke to `command_id`, returning the normalized keystroke.
    pub fn add_binding(
        &mut self,
        command_id: &str,
        defaults: &[&str],
        raw_keystroke: &str,
    ) -> Result<String, &'static str> {
        let canonical = canonicalize_keystroke(raw_keystroke).ok_or("不支持的按键组合")?;
        if !is_safe_assignable_keystroke(&canonical) {
            return Err("请使用 Ctrl / Alt / Win 组合键，或使用 F1–F12 功能键");
        }
        let mut current = self.effective_bindings(command_id, defaults);
        if !current.iter().any(|existing| existing == &canonical) {
            if current.len() >= SHORTCUT_MAX_BINDINGS_PER_COMMAND {
                return Err("单个命令最多绑定 4 组快捷键");
            }
            current.push(canonical.clone());
        }
        self.set_command_bindings(command_id, defaults, current);
        Ok(canonical)
    }

    /// Replaces one existing keystroke on `command_id` with a new canonical keystroke.
    pub fn replace_binding(
        &mut self,
        command_id: &str,
        defaults: &[&str],
        old_keystroke: &str,
        new_raw_keystroke: &str,
    ) -> Result<String, &'static str> {
        let canonical = canonicalize_keystroke(new_raw_keystroke).ok_or("不支持的按键组合")?;
        if !is_safe_assignable_keystroke(&canonical) {
            return Err("请使用 Ctrl / Alt / Win 组合键，或使用 F1–F12 功能键");
        }
        let target =
            canonicalize_keystroke(old_keystroke).unwrap_or_else(|| old_keystroke.to_string());
        let mut current = self.effective_bindings(command_id, defaults);
        if let Some(slot) = current.iter_mut().find(|existing| **existing == target) {
            *slot = canonical.clone();
        } else if !current.iter().any(|existing| existing == &canonical) {
            if current.len() >= SHORTCUT_MAX_BINDINGS_PER_COMMAND {
                return Err("单个命令最多绑定 4 组快捷键");
            }
            current.push(canonical.clone());
        }
        self.set_command_bindings(command_id, defaults, current);
        Ok(canonical)
    }

    /// Removes one keystroke from `command_id`.
    pub fn remove_binding(&mut self, command_id: &str, defaults: &[&str], keystroke: &str) {
        let target = canonicalize_keystroke(keystroke).unwrap_or_else(|| keystroke.to_string());
        let mut current = self.effective_bindings(command_id, defaults);
        current.retain(|existing| existing != &target);
        self.set_command_bindings(command_id, defaults, current);
    }

    /// Restores a single command back to its built-in default bindings.
    pub fn reset_command(&mut self, command_id: &str) {
        self.overrides.remove(command_id);
    }

    /// Clears all custom overrides while keeping `enabled` as-is.
    pub fn reset_all_overrides(&mut self) {
        self.overrides.clear();
    }
}

fn normalize_binding_list(raw_bindings: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for raw in raw_bindings {
        if out.len() >= SHORTCUT_MAX_BINDINGS_PER_COMMAND {
            break;
        }
        if let Some(canonical) = canonicalize_keystroke(&raw)
            && is_safe_assignable_keystroke(&canonical)
            && !out.iter().any(|existing| existing == &canonical)
        {
            out.push(canonical);
        }
    }
    out
}

/// Parsed representation of a canonical single-chord keystroke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedKeystroke {
    pub ctrl: bool,
    pub alt: bool,
    pub win: bool,
    pub shift: bool,
    pub key: String,
}

impl ParsedKeystroke {
    pub fn to_canonical(&self) -> String {
        let mut out = String::new();
        if self.ctrl {
            out.push_str("ctrl-");
        }
        if self.alt {
            out.push_str("alt-");
        }
        if self.win {
            out.push_str("win-");
        }
        if self.shift {
            out.push_str("shift-");
        }
        out.push_str(&self.key);
        out
    }

    pub fn has_primary_modifier(&self) -> bool {
        self.ctrl || self.alt || self.win
    }
}

/// Parses a single-chord keystroke string into normalized modifiers + lowercase key.
///
/// Supports GPUI syntax such as `"ctrl-s"`, `"ctrl-shift-tab"`, `"alt-left"`, `"ctrl-,"`,
/// `"ctrl--"`, `"f2"`, and modifier aliases (`control`, `option`, `cmd`, `super`, `meta`, `win`).
pub fn parse_keystroke(raw: &str) -> Option<ParsedKeystroke> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }

    let mut ctrl = false;
    let mut alt = false;
    let mut win = false;
    let mut shift = false;
    let mut key: Option<String> = None;

    let mut parts = trimmed.split('-').peekable();
    while let Some(part) = parts.next() {
        if part.eq_ignore_ascii_case("ctrl") || part.eq_ignore_ascii_case("control") {
            ctrl = true;
            continue;
        }
        if part.eq_ignore_ascii_case("alt") || part.eq_ignore_ascii_case("option") {
            alt = true;
            continue;
        }
        if part.eq_ignore_ascii_case("shift") {
            shift = true;
            continue;
        }
        if part.eq_ignore_ascii_case("win")
            || part.eq_ignore_ascii_case("cmd")
            || part.eq_ignore_ascii_case("super")
            || part.eq_ignore_ascii_case("meta")
            || part.eq_ignore_ascii_case("platform")
        {
            win = true;
            continue;
        }
        if part.eq_ignore_ascii_case("fn") || part.eq_ignore_ascii_case("function") {
            continue;
        }

        // Trailing `-` denotes the literal hyphen key (e.g. `ctrl--` or `ctrl-shift--`).
        if part.is_empty() {
            if parts.peek().is_some_and(|next| next.is_empty()) && trimmed.ends_with("--") {
                parts.next();
                if parts.peek().is_none() {
                    key = Some("-".to_string());
                    break;
                }
            }
            return None;
        }

        // If another `-` follows, only accept a trailing empty component meaning `-` was the key
        // (handled above) — otherwise malformed.
        if parts.peek().is_some() {
            return None;
        }

        let lower = normalize_key_name(part)?;
        key = Some(lower);
        break;
    }

    let key = key?;
    if is_modifier_key_name(&key) {
        return None;
    }

    Some(ParsedKeystroke {
        ctrl,
        alt,
        win,
        shift,
        key,
    })
}

/// Canonicalizes a keystroke string into `[ctrl-][alt-][win-][shift-]<key>`.
pub fn canonicalize_keystroke(raw: &str) -> Option<String> {
    parse_keystroke(raw).map(|parsed| parsed.to_canonical())
}

/// Returns true iff `canonical` is safe to bind as a global application shortcut.
///
/// Requires either a primary modifier (`ctrl`, `alt`, `win`) or a function key (`f1`..=`f24`),
/// and always forbids bare `escape` so modal dismissal remains reliable.
pub fn is_safe_assignable_keystroke(canonical: &str) -> bool {
    let Some(parsed) = parse_keystroke(canonical) else {
        return false;
    };
    if parsed.key == "escape" && !parsed.has_primary_modifier() {
        return false;
    }
    parsed.has_primary_modifier() || is_function_key_name(&parsed.key)
}

/// Formats a canonical keystroke for spaced pill display (e.g. `"Ctrl + Shift + P"`, `"Alt + ←"`).
pub fn format_keystroke_display(canonical: &str) -> String {
    format_keystroke_with_sep(canonical, " + ")
}

/// Formats a canonical keystroke compactly for menus and tooltips (e.g. `"Ctrl+Shift+P"`).
pub fn format_keystroke_compact(canonical: &str) -> String {
    format_keystroke_with_sep(canonical, "+")
}

fn format_keystroke_with_sep(canonical: &str, sep: &str) -> String {
    let Some(parsed) = parse_keystroke(canonical) else {
        return canonical.to_string();
    };
    let mut tokens: Vec<String> = Vec::with_capacity(5);
    if parsed.ctrl {
        tokens.push("Ctrl".to_string());
    }
    if parsed.alt {
        tokens.push("Alt".to_string());
    }
    if parsed.win {
        tokens.push("Win".to_string());
    }
    if parsed.shift {
        tokens.push("Shift".to_string());
    }
    tokens.push(display_key_label(&parsed.key));
    tokens.join(sep)
}

fn display_key_label(key: &str) -> String {
    match key {
        "left" => "←".to_string(),
        "right" => "→".to_string(),
        "up" => "↑".to_string(),
        "down" => "↓".to_string(),
        "tab" => "Tab".to_string(),
        "enter" => "Enter".to_string(),
        "space" => "Space".to_string(),
        "backspace" => "Backspace".to_string(),
        "delete" => "Delete".to_string(),
        "insert" => "Insert".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "pageup" => "PgUp".to_string(),
        "pagedown" => "PgDn".to_string(),
        "escape" => "Esc".to_string(),
        other if is_function_key_name(other) => other.to_ascii_uppercase(),
        other if other.len() == 1 => other.to_ascii_uppercase(),
        other => other.to_string(),
    }
}

fn normalize_key_name(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    if lower.is_empty() || lower.len() > 24 {
        return None;
    }
    let normalized = match lower.as_str() {
        "esc" => "escape",
        "return" => "enter",
        "del" => "delete",
        "ins" => "insert",
        "pgup" => "pageup",
        "pgdn" => "pagedown",
        "arrowleft" => "left",
        "arrowright" => "right",
        "arrowup" => "up",
        "arrowdown" => "down",
        "comma" => ",",
        "period" => ".",
        "slash" => "/",
        "backslash" => "\\",
        "semicolon" => ";",
        "quote" => "'",
        "backquote" => "`",
        "minus" => "-",
        "equal" | "plus" => "=",
        other => other,
    };
    Some(normalized.to_string())
}

fn is_modifier_key_name(key: &str) -> bool {
    matches!(
        key,
        "ctrl"
            | "control"
            | "alt"
            | "option"
            | "shift"
            | "win"
            | "cmd"
            | "super"
            | "meta"
            | "platform"
            | "fn"
            | "function"
    )
}

pub fn is_function_key_name(key: &str) -> bool {
    let Some(num_str) = key.strip_prefix('f') else {
        return false;
    };
    matches!(num_str.parse::<u8>(), Ok(1..=24))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_modifier_order_aliases_and_special_keys() {
        assert_eq!(
            canonicalize_keystroke("Shift-Ctrl-P").as_deref(),
            Some("ctrl-shift-p")
        );
        assert_eq!(
            canonicalize_keystroke("alt-ArrowLeft").as_deref(),
            Some("alt-left")
        );
        assert_eq!(canonicalize_keystroke("ctrl--").as_deref(), Some("ctrl--"));
        assert_eq!(
            canonicalize_keystroke("ctrl-shift--").as_deref(),
            Some("ctrl-shift--")
        );
        assert_eq!(canonicalize_keystroke("ctrl-,").as_deref(), Some("ctrl-,"));
        assert_eq!(canonicalize_keystroke("F2").as_deref(), Some("f2"));
        assert_eq!(
            canonicalize_keystroke("cmd-shift-k").as_deref(),
            Some("win-shift-k")
        );
        assert_eq!(canonicalize_keystroke("ctrl"), None);
        assert_eq!(canonicalize_keystroke("ctrl-shift"), None);
        assert_eq!(canonicalize_keystroke("ctrl-k ctrl-c"), None);
    }

    #[test]
    fn enforces_safe_assignable_keystroke_rules() {
        assert!(is_safe_assignable_keystroke("ctrl-s"));
        assert!(is_safe_assignable_keystroke("alt-left"));
        assert!(is_safe_assignable_keystroke("ctrl-shift-tab"));
        assert!(is_safe_assignable_keystroke("f2"));
        assert!(is_safe_assignable_keystroke("shift-f12"));
        assert!(is_safe_assignable_keystroke("ctrl--"));

        assert!(!is_safe_assignable_keystroke("a"));
        assert!(!is_safe_assignable_keystroke("shift-a"));
        assert!(!is_safe_assignable_keystroke("space"));
        assert!(!is_safe_assignable_keystroke("enter"));
        assert!(!is_safe_assignable_keystroke("escape"));
        assert!(!is_safe_assignable_keystroke("tab"));
    }

    #[test]
    fn formats_display_and_compact_labels() {
        assert_eq!(format_keystroke_display("ctrl-shift-p"), "Ctrl + Shift + P");
        assert_eq!(format_keystroke_compact("ctrl-shift-p"), "Ctrl+Shift+P");
        assert_eq!(format_keystroke_display("alt-left"), "Alt + ←");
        assert_eq!(format_keystroke_display("ctrl--"), "Ctrl + -");
        assert_eq!(format_keystroke_display("ctrl-,"), "Ctrl + ,");
        assert_eq!(format_keystroke_display("f11"), "F11");
    }

    #[test]
    fn override_lifecycle_handles_add_remove_unbind_and_restore_default() {
        let mut settings = ShortcutSettings::default();
        assert!(settings.enabled);
        assert_eq!(
            settings.effective_bindings("save_document", &["ctrl-s"]),
            vec!["ctrl-s"]
        );
        assert!(!settings.is_customized("save_document", &["ctrl-s"]));

        // Add second binding -> customized
        settings
            .add_binding("save_document", &["ctrl-s"], "ctrl-shift-s")
            .unwrap();
        assert!(settings.is_customized("save_document", &["ctrl-s"]));
        assert_eq!(
            settings.effective_bindings("save_document", &["ctrl-s"]),
            vec!["ctrl-s", "ctrl-shift-s"]
        );

        // Remove second binding -> matches default, override auto-cleaned
        settings.remove_binding("save_document", &["ctrl-s"], "ctrl-shift-s");
        assert!(!settings.is_customized("save_document", &["ctrl-s"]));
        assert!(!settings.overrides.contains_key("save_document"));

        // Explicitly unbind default -> stored as empty vec override
        settings.remove_binding("save_document", &["ctrl-s"], "ctrl-s");
        assert!(settings.is_customized("save_document", &["ctrl-s"]));
        assert!(
            settings
                .effective_bindings("save_document", &["ctrl-s"])
                .is_empty()
        );

        // Reset restores default
        settings.reset_command("save_document");
        assert!(!settings.is_customized("save_document", &["ctrl-s"]));
        assert_eq!(
            settings.effective_bindings("save_document", &["ctrl-s"]),
            vec!["ctrl-s"]
        );
    }

    #[test]
    fn sanitize_strips_invalid_keys_and_enforces_limits() {
        let mut settings = ShortcutSettings {
            enabled: false,
            overrides: BTreeMap::from([
                (
                    "save_document".to_string(),
                    vec![
                        "SHIFT-CTRL-S".to_string(),
                        "ctrl-shift-s".to_string(),
                        "a".to_string(),
                        "escape".to_string(),
                        "f2".to_string(),
                        "ctrl-alt-1".to_string(),
                        "ctrl-alt-2".to_string(),
                        "ctrl-alt-3".to_string(),
                    ],
                ),
                ("bad id with spaces".to_string(), vec!["ctrl-x".to_string()]),
                ("unbound_cmd".to_string(), vec![]),
            ]),
        };

        settings.sanitize();
        assert!(!settings.enabled);
        assert!(!settings.overrides.contains_key("bad id with spaces"));
        assert_eq!(
            settings.overrides.get("save_document").unwrap(),
            &vec![
                "ctrl-shift-s".to_string(),
                "f2".to_string(),
                "ctrl-alt-1".to_string(),
                "ctrl-alt-2".to_string(),
            ]
        );
        assert_eq!(
            settings.overrides.get("unbound_cmd").unwrap(),
            &Vec::<String>::new()
        );
    }

    #[test]
    fn replace_binding_updates_in_place_and_auto_cleans_defaults() {
        let mut settings = ShortcutSettings::default();
        let defaults = &["ctrl-p", "ctrl-k"];

        // Replace first binding in place while keeping the second binding intact
        settings
            .replace_binding("quick_open", defaults, "ctrl-p", "ctrl-j")
            .unwrap();
        assert!(settings.is_customized("quick_open", defaults));
        assert_eq!(
            settings.effective_bindings("quick_open", defaults),
            vec!["ctrl-j", "ctrl-k"]
        );

        // Reject unsafe keystroke without mutating current bindings
        assert!(
            settings
                .replace_binding("quick_open", defaults, "ctrl-j", "a")
                .is_err()
        );
        assert_eq!(
            settings.effective_bindings("quick_open", defaults),
            vec!["ctrl-j", "ctrl-k"]
        );

        // Replacing back to original default automatically drops the override entry
        settings
            .replace_binding("quick_open", defaults, "ctrl-j", "ctrl-p")
            .unwrap();
        assert!(!settings.is_customized("quick_open", defaults));
        assert!(!settings.overrides.contains_key("quick_open"));
    }
}
