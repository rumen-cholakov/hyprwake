//! Workspace identity.
//!
//! A workspace cannot be reduced to its numeric id: named workspaces and
//! special (scratchpad / "magic") workspaces both carry meaning only in their
//! name, and special workspaces have synthetic negative ids that differ
//! between sessions. Every comparison and every dispatcher target therefore
//! goes through [`WorkspaceRef::selector`].

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "Reported")]
pub struct WorkspaceRef {
    pub id: i32,
    pub name: String,
}

/// A workspace as it is written down. Hyprland 0.57 gives no id to special
/// and named ones, whose ids never meant anything.
#[derive(Deserialize)]
struct Reported {
    id: Option<i32>,
    #[serde(default)]
    name: String,
}

impl From<Reported> for WorkspaceRef {
    fn from(r: Reported) -> Self {
        let id = r.id.or_else(|| r.name.parse().ok());
        Self::new(id.unwrap_or(0), r.name)
    }
}

impl WorkspaceRef {
    pub fn new(id: i32, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
        }
    }

    /// The string Hyprland's dispatchers accept as a workspace target.
    ///
    /// * unnamed special workspace -> `special:special`
    /// * named special workspace   -> `special:<name>` (already in `name`)
    /// * plain numbered workspace  -> `<id>`
    /// * named workspace           -> `name:<name>`
    pub fn selector(&self) -> String {
        if self.name == "special" {
            return "special:special".to_string();
        }
        if self.name.starts_with("special:") {
            return self.name.clone();
        }
        if self.name == self.id.to_string() || self.name.is_empty() {
            return self.id.to_string();
        }
        format!("name:{}", self.name)
    }

    /// The workspace a dispatcher selector names, for selectors that come
    /// from outside — an external provider's reply. Accepts what
    /// [`selector`](Self::selector) produces and nothing else, so a value
    /// carrying a dispatcher flag (`"3 silent"`) or a second statement is
    /// refused rather than passed on.
    pub fn from_selector(s: &str) -> Option<Self> {
        if s.is_empty() || s.len() > 128 || s.chars().any(|c| c.is_control() || c == ' ') {
            return None;
        }
        if let Ok(id) = s.parse::<i32>() {
            return (id > 0).then(|| Self::new(id, s));
        }
        if s == "special" || s == "special:special" {
            return Some(Self::new(-99, "special"));
        }
        if let Some(name) = s.strip_prefix("special:") {
            return (!name.is_empty()).then(|| Self::new(-99, s));
        }
        let name = s.strip_prefix("name:")?;
        if name.is_empty() || name.parse::<i32>().is_ok() || name.starts_with("special") {
            return None;
        }
        Some(Self::new(0, name))
    }

    pub fn is_special(&self) -> bool {
        self.name == "special" || self.name.starts_with("special:")
    }

    /// Two workspace references denote the same workspace when their
    /// dispatcher selectors agree. Ids alone are not reliable for special
    /// workspaces, which is what makes scratchpad restore work.
    pub fn same(&self, other: &Self) -> bool {
        self.selector() == other.selector()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_selector_parses_back_to_the_workspace_it_names() {
        for ws in [
            WorkspaceRef::new(3, "3"),
            WorkspaceRef::new(7, "code"),
            WorkspaceRef::new(-99, "special"),
            WorkspaceRef::new(-98, "special:magic"),
        ] {
            let parsed = WorkspaceRef::from_selector(&ws.selector()).unwrap();
            assert!(parsed.same(&ws), "{}", ws.selector());
        }
        for bad in [
            "", "0", "-2", "3 silent", "name:", "name:4", "x", "special:", "1\n2",
        ] {
            assert_eq!(WorkspaceRef::from_selector(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_workspace_without_an_id_is_known_by_its_name() {
        // As `hyprctl -j clients` of 0.57.2 has them.
        for (json, selector) in [
            (
                r#"{"address":"special:magic","type":"special","name":"special:magic"}"#,
                "special:magic",
            ),
            (
                r#"{"address":"mail","type":"normal","name":"mail"}"#,
                "name:mail",
            ),
            (r#"{"name":"3"}"#, "3"),
            (r#"{"id":3}"#, "3"),
        ] {
            let ws: WorkspaceRef = serde_json::from_str(json).unwrap();
            assert_eq!(ws.selector(), selector);
        }
    }

    #[test]
    fn numbered_workspace_uses_id() {
        assert_eq!(WorkspaceRef::new(3, "3").selector(), "3");
    }

    #[test]
    fn named_workspace_uses_name_prefix() {
        assert_eq!(WorkspaceRef::new(7, "code").selector(), "name:code");
    }

    #[test]
    fn unnamed_special_workspace_is_qualified() {
        assert_eq!(
            WorkspaceRef::new(-99, "special").selector(),
            "special:special"
        );
    }

    #[test]
    fn named_special_workspace_passes_through() {
        assert_eq!(
            WorkspaceRef::new(-98, "special:magic").selector(),
            "special:magic"
        );
    }

    #[test]
    fn empty_name_falls_back_to_id() {
        assert_eq!(WorkspaceRef::new(2, "").selector(), "2");
    }

    #[test]
    fn special_workspaces_match_by_name_not_id() {
        // Ids for special workspaces are assigned per session and drift;
        // the name is the stable identity.
        let saved = WorkspaceRef::new(-99, "special:magic");
        let now = WorkspaceRef::new(-42, "special:magic");
        assert!(saved.same(&now));
    }

    #[test]
    fn different_workspaces_do_not_match() {
        assert!(!WorkspaceRef::new(1, "1").same(&WorkspaceRef::new(2, "2")));
    }

    #[test]
    fn is_special_detects_both_forms() {
        assert!(WorkspaceRef::new(-99, "special").is_special());
        assert!(WorkspaceRef::new(-98, "special:term").is_special());
        assert!(!WorkspaceRef::new(1, "1").is_special());
    }
}
