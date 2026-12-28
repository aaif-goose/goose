use std::ffi::OsStr;
use std::path::PathBuf;
use std::{fs, io};

fn main() -> io::Result<()> {
    const DEFINITIONS: &str = "src/declarative/definitions";
    println!("cargo:rerun-if-changed={DEFINITIONS}");
    let mut files = fs::read_dir(DEFINITIONS)?.collect::<io::Result<Vec<_>>>()?;
    files.sort_by_key(|file| file.file_name());

    let mut bundle = Vec::new();
    for file in files {
        let path = file.path();
        if path.extension() == Some(OsStr::new("json")) {
            let config: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
            serde_json::to_writer(&mut bundle, &config)?;
            bundle.push(b'\n');
        }
    }

    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR must be set"));
    fs::write(
        out.join("providers.jsonl.zst"),
        zstd::encode_all(bundle.as_slice(), 19)?,
    )
}
