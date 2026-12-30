//! What `doctor` says about Hyprland and its settings.

use super::{options, Wire};
use crate::compositor::Compositor;
use crate::config::{Config, GroupMode, LayoutMode};
use crate::doctor::{Check, Status};
use crate::layout::LayoutOptions;

pub fn all(desktop: &(impl Compositor + Wire), config: &Config) -> Vec<Check> {
    let version = match desktop.version() {
        Ok(version) => version,
        Err(e) => return vec![Check::new("hyprland", Status::Fail, e.to_string())],
    };
    let mut out = vec![version_check(&version)];
    out.push(layout_check(config, &options::read(desktop)));
    out.extend(groups_check(config, &version));
    out
}

/// The version as numbers, as far as it has any.
fn numbers(version: &str) -> (u32, u32) {
    let mut parts = version
        .trim_start_matches('v')
        .split(['.', '-'])
        .map(|p| p.parse().ok());
    let mut next = || parts.next().flatten().unwrap_or(0);
    (next(), next())
}

pub fn at_least(version: &str, least: (u32, u32)) -> bool {
    numbers(version) >= least
}

/// The Lua dispatcher syntax, which every restore call uses, came with 0.55.
fn version_check(version: &str) -> Check {
    if at_least(version, (0, 55)) {
        return Check::new("hyprland", Status::Ok, version);
    }
    Check::new(
        "hyprland",
        Status::Fail,
        format!("{version} is below 0.55; the Lua dispatchers restore needs are absent"),
    )
}

/// Whether saved split trees will be rebuilt, and whether the compositor
/// will keep them.
///
/// With `dwindle:preserve_split` off, Hyprland re-derives every split's
/// orientation from the shape of its box, so a rebuilt tree holds only while
/// the shapes do; capture already scores a tree that relies on anything else
/// as unreachable. Worth a warning only when replay is turned on.
fn layout_check(config: &Config, opts: &LayoutOptions) -> Check {
    let mode = config.restore.layout;
    let kind = opts.kind();
    let detail = match (mode, &kind) {
        (LayoutMode::Off, _) => {
            return Check::new("layout", Status::Ok, "off: no trees recorded or rebuilt")
        }
        (LayoutMode::ReadingOrder, _) => {
            return Check::new(
                "layout",
                Status::Ok,
                "reading order; trees are recorded, but only layout = \"best-effort\" rebuilds them",
            )
        }
        (_, None) => {
            return Check::new(
                "layout",
                Status::Warn,
                format!(
                    "general:layout is {}, which hyprwake cannot read; workspaces restore in reading order",
                    opts.layout
                ),
            )
        }
        (_, Some(kind)) => format!(
            "{} rebuilding of {kind} layouts",
            if mode == LayoutMode::Strict { "strict" } else { "best-effort" }
        ),
    };
    if opts.layout == "dwindle" && !opts.preserve_split {
        return Check::new(
            "layout",
            Status::Warn,
            format!(
                "{detail}; dwindle:preserve_split is off, so Hyprland re-derives split \
                 orientations from window shapes and a rebuilt tree can reflow when resized"
            ),
        );
    }
    Check::new("layout", Status::Ok, detail)
}

/// Putting a window into a group by address came with 0.56. Only worth a
/// line when regrouping is on.
fn groups_check(config: &Config, version: &str) -> Option<Check> {
    if config.restore.groups != GroupMode::Regroup {
        return None;
    }
    Some(if numbers(version) >= (0, 56) {
        Check::new("groups", Status::Ok, "window groups are rebuilt on restore")
    } else {
        Check::new(
            "groups",
            Status::Warn,
            format!(
                "rebuilding window groups needs Hyprland 0.56, and this is {version}; groups \
                 will come back as separate windows"
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_gate_matches_the_lua_era() {
        let status = |v| version_check(v).status;
        for good in ["0.56.2", "0.55.0", "1.0.0", "v0.56.2", "0.56-dirty"] {
            assert_eq!(status(good), Status::Ok, "{good}");
        }
        for old in ["0.54.1", "0.41.2", "unknown"] {
            assert_eq!(status(old), Status::Fail, "{old}");
        }
    }

    #[test]
    fn layout_replay_without_preserve_split_is_a_warning() {
        let mut config: Config = toml::from_str("").unwrap();
        let opts = LayoutOptions::default();
        config.restore.layout = LayoutMode::ReadingOrder;
        assert_eq!(layout_check(&config, &opts).status, Status::Ok);
        config.restore.layout = LayoutMode::default();
        let warn = layout_check(&config, &opts);
        assert_eq!(warn.status, Status::Warn);
        assert!(warn.detail.contains("preserve_split"), "{}", warn.detail);
        let kept = LayoutOptions {
            preserve_split: true,
            ..opts.clone()
        };
        assert_eq!(layout_check(&config, &kept).status, Status::Ok);
        let foreign = LayoutOptions {
            layout: "somebody's plugin".into(),
            ..opts
        };
        assert!(layout_check(&config, &foreign)
            .detail
            .contains("cannot read"));
    }

    #[test]
    fn regrouping_on_an_old_hyprland_is_a_warning() {
        let mut config: Config = toml::from_str("").unwrap();
        assert!(
            groups_check(&config, "0.55.4").is_none(),
            "silent unless regrouping"
        );
        config.restore.groups = GroupMode::Regroup;
        assert_eq!(groups_check(&config, "0.56.2").unwrap().status, Status::Ok);
        assert_eq!(
            groups_check(&config, "0.55.4").unwrap().status,
            Status::Warn
        );
    }
}
