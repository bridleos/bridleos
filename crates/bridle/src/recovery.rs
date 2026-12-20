//! Personal recovery is independent of the daemon, project and plugin loader.
use crate::print_json;
use serde_json::{Value, json};
use std::{env, fs, os::unix::fs::OpenOptionsExt, path::PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn file() -> Result<PathBuf> {
    let absolute = |key| {
        env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let base = absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|p| p.join(".config")))
        .ok_or("set HOME or XDG_CONFIG_HOME for personal surface settings")?;
    Ok(base.join("bridle/surfaces.json"))
}

fn defaults() -> Value {
    json!({"personal":null,"disabled":[],"failures":{}})
}

pub fn read() -> Result<Value> {
    match fs::read(file()?) {
        Ok(bytes) => {
            let state: Value = serde_json::from_slice(&bytes)
                .map_err(|e| format!("invalid personal settings ({e}); use --safe reset"))?;
            if !state["failures"].is_object()
                || !state["disabled"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().all(|id| id.is_string() && id != "cli"))
                || !(state["personal"].is_null() || state["personal"].is_string())
            {
                return Err("invalid personal settings; use --safe reset".into());
            }
            Ok(state)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(defaults()),
        Err(e) => Err(e.into()),
    }
}

fn update(reset: bool, change: impl FnOnce(&mut Value)) -> Result<Value> {
    let path = file()?;
    fs::create_dir_all(path.parent().unwrap())?;
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut state = if reset { defaults() } else { read()? };
    change(&mut state);
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let out = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    serde_json::to_writer_pretty(out, &state)?;
    fs::rename(tmp, path)?;
    Ok(state)
}

pub fn safe(args: &[String]) -> Result<()> {
    let state = match args {
        [] => read()?,
        [action] if action == "list" => read()?,
        [action, id] if action == "disable" && !id.is_empty() && id != "cli" => {
            update(false, |s| {
                let disabled = s["disabled"].as_array_mut().unwrap();
                if !disabled.contains(&json!(id)) {
                    disabled.push(json!(id));
                }
            })?
        }
        [action] if action == "restore" => update(false, |s| s["personal"] = json!("cli"))?,
        [action] if action == "reset" => update(true, |_| {})?,
        _ => {
            return Err("usage: bridleos --safe [list | disable ID | restore | reset] (cli is always available)".into());
        }
    };
    print_json(&state);
    Ok(())
}

pub fn failure(id: &str, detail: &str) -> String {
    if let Err(e) = update(false, |s| s["failures"][id] = json!(detail)) {
        eprintln!("could not save surface failure: {e}");
    }
    format!("surface {id:?}: {detail}; try bridleos --safe")
}
