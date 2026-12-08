use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::PathBuf;

fn main() -> io::Result<()> {
    let output_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR must be set"));
    for name in [
        "canonical_models.json",
        "canonical_mapping_report.json",
        "provider_metadata.json",
    ] {
        let path = format!("src/canonical/data/{name}");
        println!("cargo:rerun-if-changed={path}");
        let input = BufReader::new(File::open(path)?);
        let compressed = zstd::encode_all(input, 19)?;
        fs::write(output_dir.join(format!("{name}.zst")), compressed)?;
    }
    Ok(())
}
