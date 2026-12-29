//! Packs the Worker in `edge/`: WebAssembly, and the JavaScript that Cloudflare needs around it, all of it generated.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;

use wasm_bindgen_cli_support::Bindgen;

/// What Cloudflare starts.
pub const MAIN: &str = "worker.js";
/// All the files, in the directory that `build` was given.
pub const FILES: [&str; 3] = [MAIN, "edge.js", "edge_bg.wasm"];

const MAIN_TEXT: &str = "\
import { answer, initSync } from \"./edge.js\";
import module from \"./edge_bg.wasm\";
initSync({ module });
export default { fetch: answer };
";

pub fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new(".")).to_owned()
}

/// Compiles the Worker in `target`, cargo's directory for it, and writes its files into `out`. One at a time: cargo takes
/// its output away for a moment while it writes it anew.
pub fn build(target: &Path, out: &Path) -> Result<(), String> {
    let (root, wasm) = (repository(), "wasm32-unknown-unknown");
    let failed = |error: std::io::Error| format!("{}: {error}", target.display());
    std::fs::create_dir_all(target).map_err(failed)?;
    let lock = File::create(target.join("edge.lock")).map_err(failed)?;
    lock.lock().map_err(failed)?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let args = ["build", "--locked", "--quiet", "--package", "muztazh-edge", "--profile", "edge", "--target", wasm];
    let status = Command::new(cargo).args(args).arg("--target-dir").arg(target).current_dir(&root).status();
    let status = status.map_err(|error| format!("cargo: {error}"))?;
    if !status.success() {
        return Err(format!("cargo: {status}"));
    }
    let bound = Bindgen::new()
        .input_path(target.join(wasm).join("edge/muztazh_edge.wasm"))
        .out_name("edge")
        .web(true)
        .and_then(|bindgen| bindgen.typescript(false).generate(out));
    bound.map_err(|error| format!("wasm-bindgen: {error:#}"))?;
    let main = out.join(MAIN);
    std::fs::write(&main, MAIN_TEXT).map_err(|error| format!("{}: {error}", main.display()))
}
