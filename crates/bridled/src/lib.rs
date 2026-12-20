pub mod server;

#[cfg(test)]
extern crate self as bridled;
#[cfg(test)]
#[path = "../tests/support/codex.rs"]
mod codex;
#[cfg(test)]
#[allow(dead_code)]
#[path = "../tests/support/songbook.rs"]
mod songbook;

#[cfg(test)]
#[tokio::test]
#[ignore = "requires Node, Playwright, Chromium and bwrap"]
async fn confined_codex_preview() {
    codex::preview(true).await;
}
