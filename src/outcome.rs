//! What became of each saved window, for a report that people and scripts can
//! both use.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum Became {
    /// Launched, and where it was.
    Restored,
    /// It was open already, and stayed or was put where it was.
    AlreadyOpen,
    /// Open, but on another workspace than it was saved on.
    Elsewhere { workspace: String },
    /// Launched, and no window came in the time given. One that comes later
    /// is still put in its place, if the watcher runs.
    NeverAppeared,
    /// Its program was to reopen it, and did not in the time given.
    NotReopened,
    /// It could not be launched.
    Failed { why: String },
    /// Nothing was to be launched, and it is not open.
    NotOpen,
}

impl Became {
    /// Whether the window is there and where it should be.
    pub fn good(&self) -> bool {
        matches!(self, Became::Restored | Became::AlreadyOpen)
    }
}

/// One saved window.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WindowOutcome {
    /// Its place in the session's list.
    pub client: usize,
    pub class: String,
    pub workspace: String,
    /// The compositor's handle for it, if it is open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(flatten)]
    pub became: Became,
}

/// One workspace whose tiling was to be put back.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LayoutOutcome {
    pub workspace: String,
    pub rebuilt: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_says_what_became_of_it_in_one_flat_object() {
        let window = |became| WindowOutcome {
            client: 3,
            class: "foot".into(),
            workspace: "2".into(),
            address: None,
            became,
        };
        assert_eq!(
            serde_json::to_string(&window(Became::NeverAppeared)).unwrap(),
            r#"{"client":3,"class":"foot","workspace":"2","result":"never-appeared"}"#
        );
        let why = "not found".to_string();
        assert_eq!(
            serde_json::to_value(window(Became::Failed { why })).unwrap()["why"],
            "not found"
        );
    }
}
