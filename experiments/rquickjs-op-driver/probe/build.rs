use std::{collections::BTreeMap, env, fs, io::Write as _, path::PathBuf};

fn main() {
    let input = "src/public-modules.json";
    println!("cargo:rerun-if-changed={input}");
    let sources: BTreeMap<String, String> = serde_json::from_slice(&fs::read(input).unwrap()).unwrap();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let quality = if env::var("PROFILE").as_deref() == Ok("release") { 11 } else { 4 };
    let mut blob = Vec::new();
    let mut index = fs::File::create(out.join("builtin_index.rs")).unwrap();
    writeln!(index, "&[").unwrap();
    for (name, source) in &sources {
        let start = blob.len();
        {
            let mut compressor = brotli::CompressorWriter::new(&mut blob, 4096, quality, 22);
            compressor.write_all(source.as_bytes()).unwrap();
        }
        writeln!(index, "    ({name:?}, {start}, {}),", blob.len()).unwrap();
    }
    writeln!(index, "]").unwrap();
    println!("cargo:warning={} builtins compressed to {} bytes", sources.len(), blob.len());
    fs::write(out.join("builtins.br"), blob).unwrap();
}
