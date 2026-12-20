//! Local tool authoring. A dedicated managed mount avoids remounting the editor,
//! altering its manifest or sharing its grants. Only explicit --approve can publish.
#[path = "../../../plugins/tool-transpose/recipe.rs"]
mod recipe;
use bridle_plugin::{PLUGINS_DIR_NAME, PluginManifest, ProjectManifest, bundle_plugin_dir};
use bridle_rpc::call_daemon;
use recipe::{COMMAND, CONTRACT, ID};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CACHE: &str = "disabled-generated-transpose";
const CONFIG: &str =
    "[app]\nname='managed-tool'\n[[plugins]]\nid='generated-transpose'\nsource='bundle'\n";

// No path supplied by a builder. The program receives only synthetic JSON lines.
async fn verify(source: &str) -> Result<()> {
    let mut child = Command::new("/usr/bin/bwrap")
        .env_clear()
        .current_dir("/")
        .args([
            "--unshare-all",
            "--die-with-parent",
            "--new-session",
            "--cap-drop",
            "ALL",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--remount-ro",
            "/",
            "/usr/bin/python3",
            "-IS",
            "-c",
            source,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("cannot launch /usr/bin/bwrap: {e}"))?;
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap().take(65537);
    let mut expected = vec![Some(json!({"ok":true})), Some(json!("pong"))];
    for (i, method) in ["plugin.init", "plugin.ping"].iter().enumerate() {
        input
            .write_all(
                format!(
                    "{}\n",
                    json!({"jsonrpc":"2.0","id":i,"method":method,"params":{}})
                )
                .as_bytes(),
            )
            .await?;
    }
    for (args, result) in recipe::examples() {
        let req = json!({"jsonrpc":"2.0","id":expected.len(),"method":"command.run","params":{"command":COMMAND,"args":args}});
        input.write_all(format!("{req}\n").as_bytes()).await?;
        expected.push(result);
    }
    drop(input);
    let mut text = String::new();
    output.read_to_string(&mut text).await?;
    if text.len() > 65536
        || !child.wait().await?.success()
        || text.lines().count() != expected.len()
    {
        return Err(
            "isolated tool verification failed; check bwrap, user namespaces and system Python"
                .into(),
        );
    }
    for (i, (line, want)) in text.lines().zip(expected).enumerate() {
        let resp: Value = serde_json::from_str(line)?;
        let valid = match want {
            Some(result) => resp.get("error").is_none() && resp.get("result") == Some(&result),
            None => resp.get("result").is_none() && resp["error"]["code"].is_i64(),
        };
        if !valid || resp["id"] != i || resp["jsonrpc"] != "2.0" {
            return Err(format!("independent verification failed at case {i}").into());
        }
    }
    Ok(())
}

fn build(dir: &Path, builder: impl FnOnce() -> String) -> Result<()> {
    fs::create_dir(dir.join("bundle"))?;
    fs::write(dir.join("bridle.toml"), CONFIG)?;
    fs::write(dir.join("bundle/plugin.toml"), CONTRACT)?;
    fs::write(dir.join("bundle/main.py"), builder())?;
    Ok(())
}

fn check_dir(path: &Path) -> Result<()> {
    if !path.symlink_metadata()?.is_dir() {
        return Err("expected a real managed directory".into());
    }
    Ok(())
}

fn inspect(dir: &Path) -> Result<(String, String)> {
    check_dir(dir)?;
    check_dir(&dir.join("bundle"))?;
    for item in fs::read_dir(dir)? {
        let item = item?;
        match item.file_name().to_str() {
            Some("bundle") => (),
            Some("bridle.toml") if item.file_type()?.is_file() => (),
            Some(".bridle") if item.file_type()?.is_dir() => {
                for entry in fs::read_dir(item.path())? {
                    let entry = entry?;
                    use std::os::unix::fs::MetadataExt;
                    if !entry.file_type()?.is_file() || entry.metadata()?.nlink() != 1 {
                        return Err("unsafe tool state".into());
                    }
                }
            }
            _ => return Err("unexpected managed tool files".into()),
        }
    }
    if fs::read_to_string(dir.join("bridle.toml"))? != CONFIG {
        return Err("changed tool mount".into());
    }
    let (files, hash) = bundle_plugin_dir(dir.join("bundle"))?;
    if files.len() != 2
        || files.get("plugin.toml").map(String::as_str) != Some(CONTRACT)
        || hash != recipe::LOCAL_SHA256
    {
        return Err("unrecognized tool bundle; roll back if installed, then move the disabled cache aside to regenerate".into());
    }
    Ok((
        hash,
        files.get("main.py").ok_or("missing executable")?.clone(),
    ))
}

async fn available(socket: &Path, path: &Path, args: Option<String>) -> Result<Value> {
    if let Some(raw) = args {
        let args: Value = serde_json::from_str(&raw)?;
        return Ok(call_daemon(
            socket,
            "command.run",
            json!({"path":path,"command":COMMAND,"args":args}),
        )
        .await?);
    }
    Ok(json!({"status":"available","command":COMMAND,"path":path}))
}

async fn live(socket: &Path, path: &Path, managed: bool) -> Result<bool> {
    let catalog = call_daemon(socket, "command.list", json!({"path":path})).await?;
    let contract = PluginManifest::parse_str(CONTRACT)?.commands.remove(0);
    for cmd in catalog["commands"].as_array().ok_or("invalid catalog")? {
        if cmd["name"] != COMMAND {
            continue;
        }
        if cmd["input_schema"] != json!(contract.input_schema)
            || cmd["output_schema"] != json!(contract.output_schema)
        {
            return Err("incompatible command already registered".into());
        }
        let info = call_daemon(
            socket,
            "plugin.inspect",
            json!({"path":path,"plugin_id":cmd["plugin_id"]}),
        )
        .await?;
        if managed && (cmd["plugin_id"] != ID || info["active_sha256"] != recipe::LOCAL_SHA256) {
            return Err("active tool does not match the reviewed bundle".into());
        }
        let grants = info["granted_capabilities"]
            .as_array()
            .ok_or("unknown grants")?;
        let caps: Vec<bridle_core::Capability> =
            serde_json::from_value(cmd["required_capabilities"].clone())?;
        if caps.iter().any(|c| {
            c.tier() == bridle_core::ConsequenceTier::Tier2ApprovalRequired
                && !grants.contains(&json!(c))
        }) {
            return Err("tool permission blocked".into());
        }
        return Ok(true);
    }
    Ok(false)
}

pub async fn run(
    socket: &Path,
    request: &str,
    approve: Option<&str>,
    args: Option<String>,
    rollback: bool,
) -> Result<Value> {
    if !recipe::matches(request) {
        return Err("no local recipe for this request".into());
    }
    let root = std::env::current_dir()?.canonicalize()?;
    let managed = root.join(".bridle");
    if managed.is_symlink() {
        return Err("unsafe managed directory".into());
    }
    call_daemon(socket, "project.attach", json!({"path":root})).await?;
    check_dir(&managed)?;
    let active = managed.join(ID);
    let cache = managed.join(CACHE);
    let params = json!({"path":active});
    if rollback {
        if !active.try_exists()? {
            return Err("no managed installation to roll back".into());
        }
        check_dir(&active)?;
        if cache.symlink_metadata().is_ok() {
            return Err("move the disabled cache aside before rollback".into());
        }
        match call_daemon(socket, "project.unmount", params).await {
            Ok(_) | Err(bridle_rpc::RpcError::Remote { code: -32004, .. }) => (),
            Err(e) => return Err(e.into()),
        }
        rename(&active, &cache)?;
        return Ok(json!({"status":"rolled_back"}));
    }
    if live(socket, &root, false).await? {
        return available(socket, &root, args).await;
    }
    // Disabled, pending or failed configured providers must not be bypassed.
    for p in ProjectManifest::load_from_dir(&root)?.0.plugins {
        bridle_plugin::validate_plugin_id(&p.id)?;
        let local = root.join(PLUGINS_DIR_NAME).join(&p.id);
        let dir = if local.join("plugin.toml").is_file() {
            local
        } else {
            root.join(p.source)
        };
        let (manifest, _) = PluginManifest::load_from_dir(dir).map_err(|_| {
            format!(
                "unknown commands: cannot inspect configured plugin {}",
                p.id
            )
        })?;
        if p.id == ID || manifest.commands.iter().any(|c| c.name == COMMAND) {
            return Err(
                "configured tool unavailable: check permissions or disabled plugins".into(),
            );
        }
    }
    let installed = active.try_exists()?;
    let cached = cache.try_exists()?;
    let stage = tempfile::tempdir()?;
    let (dir, source): (&Path, &str) = if installed {
        (&active, "installed")
    } else if cached {
        (&cache, "local")
    } else {
        build(stage.path(), recipe::build)?;
        (stage.path(), "generated")
    };
    let (hash, code) = inspect(dir)?;
    if approve.is_some_and(|pin| pin != hash) {
        return Err("bundle differs from approval".into());
    }
    if installed {
        call_daemon(socket, "project.attach", params.clone()).await?;
        if live(socket, &active, true).await? {
            return available(socket, &active, args).await;
        }
    }
    if args.is_some() {
        return Err("tool unavailable; review permissions before use".into());
    }
    tokio::time::timeout(Duration::from_secs(4), verify(&code))
        .await
        .map_err(|_| "isolated verification timed out")??;
    if inspect(dir)?.0 != hash {
        return Err("bundle changed during review".into());
    }
    if approve.is_none() {
        return Ok(
            json!({"status":"verified","source":source,"sha256":hash,"path":active,"command":COMMAND,"permission":"process.spawn: unsandboxed Python with user access after approval","undo":"--rollback","code":code}),
        );
    }
    if !installed {
        if cached {
            rename(&cache, &active)?
        } else {
            let stage = tempfile::tempdir_in(&managed)?;
            build(stage.path(), || code)?;
            if inspect(stage.path())?.0 != hash {
                return Err("installation changed".into());
            }
            rename(stage.path(), &active)?;
        }
    }
    if inspect(&active)?.0 != hash {
        return Err("published bundle changed".into());
    }
    call_daemon(socket, "project.attach", params).await?;
    if !live(socket, &active, true).await? {
        let result=call_daemon(socket,"plugin.approve",json!({"path":active,"plugin_id":ID,"expected_sha256":hash,"capabilities":["process.spawn"]})).await?;
        if result["status"] != "active" || !live(socket, &active, true).await? {
            return Err("activation failed; use --rollback".into());
        }
    }
    Ok(json!({"status":"active","sha256":hash,"path":active}))
}

#[test]
fn generated_bundle_matches_local_catalog() {
    let tmp = tempfile::tempdir().unwrap();
    build(tmp.path(), recipe::build).unwrap();
    assert_eq!(
        bundle_plugin_dir(tmp.path().join("bundle")).unwrap().1,
        recipe::LOCAL_SHA256
    );
    assert!(!recipe::matches("Do not transpose this"));
    for text in [
        "Can you not transpose this?",
        "Please don’t transpose",
        "How does a capo differ from transposition?",
        "Can you explain why transpose failed?",
    ] {
        assert!(!recipe::matches(text), "{text}");
    }
}

#[tokio::test]
#[ignore = "requires Linux bwrap and Python 3"]
async fn reject_faulty_candidates_in_isolation() {
    let code = recipe::build();
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("escape");
    verify(&code).await.unwrap();
    for faulty in [
        code.replace("shift[bass]", "bass"),
        code.replace("return '['", "return 'lyrics['"),
        code.replace("semitones % 12", "abs(semitones) % 12"),
        code.replace("raise ValueError('unsupported chord')", "return token[0]"),
        format!("open({marker:?},'w')\n{code}"),
    ] {
        assert_ne!(code, faulty);
        assert!(verify(&faulty).await.is_err());
    }
    assert!(!marker.exists());
}

fn rename(from: &Path, to: &Path) -> Result<()> {
    use std::ffi::CString;
    let src = CString::new(from.as_os_str().as_encoded_bytes())?;
    let dest = CString::new(to.as_os_str().as_encoded_bytes())?;
    // SAFETY: both C strings remain alive through the syscall.
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            src.as_ptr(),
            libc::AT_FDCWD,
            dest.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
