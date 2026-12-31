//! docs/session.schema.json is a promise to other tools. It is held against
//! what is written, field by field: nothing written that it does not name,
//! nothing it requires that is not written.

use serde_json::{json, Value};

fn schema() -> Value {
    serde_json::from_str(include_str!("../docs/session.schema.json")).unwrap()
}

/// As much of JSON Schema as that file uses, and strict where the file is
/// lenient: a property it does not name is an error here.
fn check(value: &Value, schema: &Value, root: &Value, at: &str) -> Result<(), String> {
    let Some(rules) = schema.as_object() else {
        return Ok(()); // `true`: anything
    };
    if let Some(name) = rules.get("$ref").and_then(Value::as_str) {
        let name = name.strip_prefix("#/$defs/").unwrap();
        return check(value, &root["$defs"][name], root, at);
    }
    if let Some(options) = rules.get("anyOf").and_then(Value::as_array) {
        let errors: Vec<String> = options
            .iter()
            .filter_map(|o| check(value, o, root, at).err())
            .collect();
        return if errors.len() < options.len() {
            Ok(())
        } else {
            Err(errors.join(" / "))
        };
    }
    for (key, rule) in rules {
        let fine = match key.as_str() {
            "const" => value == rule,
            "enum" => rule.as_array().unwrap().contains(value),
            "type" => {
                let is = |t: &Value| match t.as_str().unwrap() {
                    "object" => value.is_object(),
                    "array" => value.is_array(),
                    "string" => value.is_string(),
                    "boolean" => value.is_boolean(),
                    "null" => value.is_null(),
                    "integer" => value.is_i64() || value.is_u64(),
                    "number" => value.is_number(),
                    other => panic!("type {other}"),
                };
                rule.as_array()
                    .map_or_else(|| is(rule), |any| any.iter().any(is))
            }
            "minimum" => value.as_f64().is_none_or(|v| v >= rule.as_f64().unwrap()),
            "maximum" => value.as_f64().is_none_or(|v| v <= rule.as_f64().unwrap()),
            "minItems" => value.as_array().unwrap().len() >= rule.as_u64().unwrap() as usize,
            "maxItems" => value.as_array().unwrap().len() <= rule.as_u64().unwrap() as usize,
            "minLength" => !value.as_str().unwrap().is_empty(),
            "maxLength" => value.as_str().unwrap().len() <= rule.as_u64().unwrap() as usize,
            "required" => {
                for name in rule.as_array().unwrap() {
                    if value.get(name.as_str().unwrap()).is_none() {
                        return Err(format!("{at}: {name} is missing"));
                    }
                }
                true
            }
            "properties" => {
                // Not an object: for "type" to say.
                for (name, inner) in value.as_object().into_iter().flatten() {
                    let rule = rule
                        .get(name)
                        .ok_or_else(|| format!("{at}.{name} is not in the schema"))?;
                    check(inner, rule, root, &format!("{at}.{name}"))?;
                }
                true
            }
            "items" => {
                for (i, inner) in value.as_array().unwrap().iter().enumerate() {
                    check(inner, rule, root, &format!("{at}[{i}]"))?;
                }
                true
            }
            "$schema" | "$id" | "$defs" | "title" | "description" | "format" => true,
            other => panic!("this check does not know the keyword {other}"),
        };
        if !fine {
            return Err(format!("{at}: {value} breaks {key}: {rule}"));
        }
    }
    Ok(())
}

/// Every field there is, set to something.
fn everything() -> Value {
    json!({
        "schema_version": 2, "created_by": "0.3.0", "name": "thesis",
        "created_at": "2026-12-22T12:00:00Z", "hyprland_version": "0.56.2",
        "compositor": {"name": "Hyprland", "version": "0.56.2"},
        "instance": "abc_1", "scope": ["3"], "project": "{home}/Work/thesis",
        "monitors": [{
            "name": "eDP-1", "width": 1920, "height": 1200, "transform": 0,
            "active_workspace": {"id": 3, "name": "3"}, "focused": true,
            "make": "BOE", "model": "x", "serial": "", "scale": 1.25, "position": [0, 0]
        }],
        "workspaces": [{
            "workspace": {"id": 3, "name": "3"}, "monitor": "eDP-1",
            "layout": {"node": "split", "axis": "horizontal", "ratio": 0.5,
                       "a": {"node": "leaf", "client": 0}, "b": {"node": "leaf", "client": 1}},
            "layout_kind": "dwindle", "layout_confidence": 1.0
        }, {
            "workspace": {"id": 4, "name": "4"}, "monitor": "eDP-1", "layout": null,
            "columns": [{"width": 0.5, "clients": [0]}, {"width": 0.75, "clients": [1], "heights": [1.0]}],
            "layout_kind": "scrolling", "layout_confidence": 1.0
        }],
        "clients": [client(0), client(1)],
        "browser_profiles": [{
            "class": "chrome", "directory": "Default", "name": "Me", "workspace": "2"
        }]
    })
}

fn client(n: i32) -> Value {
    json!({
        "address": "0x1", "class": "foot", "initial_class": "foot", "title": "t",
        "workspace": {"id": 3, "name": "3"}, "monitor": "eDP-1",
        "at": [n * 900, 0], "size": [900, 1200], "floating": false, "pinned": false,
        "fullscreen": 0, "focus_history_id": n, "group": 0, "group_position": n, "group_shown": true,
        "identity": {"executable": "/usr/bin/foot", "initial_title": "foot", "provider": "foot"},
        "launch": {"argv": ["foot"], "spawn": true, "provider": "foot", "provider_state": {"a": 1}}
    })
}

#[test]
fn what_is_written_is_what_the_schema_says() {
    let session = hyprwake::session::parse_session(&everything().to_string()).unwrap();
    let written = serde_json::to_value(&session).unwrap();
    let schema = schema();
    check(&written, &schema, &schema, "session").unwrap();
    // And nothing given was lost on the way, so all of it was checked.
    for (key, value) in everything().as_object().unwrap() {
        if key != "clients" && key != "created_at" {
            assert_eq!(&written[key], value, "{key}");
        }
    }
}

#[test]
fn the_check_would_notice() {
    let schema = schema();
    let broken = |change: fn(&mut Value)| {
        let mut v = everything();
        change(&mut v);
        check(&v, &schema, &schema, "session").unwrap_err()
    };
    assert!(broken(|v| v["clients"][0]["new_field"] = json!(1)).contains("not in the schema"));
    assert!(broken(|v| v["workspaces"][0]["layout"]["axis"] = json!("sideways")).contains("axis"));
    assert!(broken(|v| v["monitors"][0]["position"] = json!([1])).contains("minItems"));
}
