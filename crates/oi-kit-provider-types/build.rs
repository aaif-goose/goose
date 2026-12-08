use std::path::PathBuf;
use std::{fs, io};

fn main() -> io::Result<()> {
    let output_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR must be set"));
    for name in [
        "canonical_models.json",
        "canonical_mapping_report.json",
        "provider_metadata.json",
    ] {
        let path = format!("src/canonical/data/{name}");
        println!("cargo:rerun-if-changed={path}");
        let json: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
        let compact = serde_json::to_vec(&json)?;
        let compressed = zstd::encode_all(compact.as_slice(), 19)?;
        fs::write(output_dir.join(format!("{name}.zst")), compressed)?;
    }
    Ok(())
}
