//! Explicit allowlist: ship the distribution's sources in the launcher itself.
//! No project, environment or source checkout lookup at runtime.
use std::{fs, path::Path};

type Files = &'static [(&'static str, &'static [u8])];
macro_rules! bundle {
    ($id:literal, $($path:literal),+) => {
        &[("plugin.toml", include_bytes!(concat!("../../../plugins/", $id, "/plugin.toml"))),
          $(($path, include_bytes!(concat!("../../../plugins/", $id, "/", $path)))),+]
    };
}

pub fn extract(id: &str, dest: &Path) -> std::io::Result<()> {
    let files: Files = match id {
        "song-to-html" => bundle!("song-to-html", "main.py"),
        "songbook-web" => bundle!(
            "songbook-web",
            "assets/index.html",
            "assets/editor.js",
            "README.md"
        ),
        "api-http-ws" => bundle!("api-http-ws", "main.py"),
        "adaptation-stage" => bundle!("adaptation-stage", "main.py"),
        "agent-claude-code" => bundle!("agent-claude-code", "main.py", "README.md"),
        "budget-default" => bundle!("budget-default", "main.py"),
        "mcp-server" => bundle!("mcp-server", "main.py", "README.md"),
        _ => return Err(std::io::Error::other("plugin not installed")),
    };
    fs::create_dir(dest)?;
    for (name, bytes) in files {
        let path = dest.join(name);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, bytes)?;
    }
    Ok(())
}
