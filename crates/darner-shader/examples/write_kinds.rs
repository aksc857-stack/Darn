//! CPU-only inventory of native shader write instructions in external containers.
//!
//! A dispatch is not necessarily a buffer writer. Before changing indirect
//! argument batching, measure how often the recorded programs can write buffers,
//! images, or arbitrary addresses. This inventory is static: it does not prove
//! that an instruction executes, that two resources cannot alias, or that moving
//! a clamp across a dispatch is safe. It never creates a GPU device or pipeline.
//! Output is a CSV of container hashes and counts, never shader bytes or code.
//!
//! `cargo run --locked -p darner-shader --example write_kinds -- EXTERNAL_DIR`
//! Redirect the report outside the repository, as with other title-derived data.

use std::error::Error;
use darner_shader::{Container, FourCC, HwStage, gfx10, native_programs};

#[derive(Default)]
struct Counts {
    instructions: usize,
    buffer: usize,
    image: usize,
    address: usize,
    unknown: usize,
    compute: usize,
    wave64: usize,
    vgprs: u16,
    threads: u64,
    lds: u32,
}

fn inspect(bytes: &[u8]) -> Result<Counts, darner_shader::ShaderError> {
    use gfx10::Encoding;
    let container = Container::parse(bytes)?;
    let part = container.part(FourCC::DXIL).or(container.part(FourCC::ACCC))
        .ok_or(darner_shader::ShaderError::Malformed("no native program part"))?;
    let programs = native_programs(part.data)?;
    let mut counts = Counts::default();
    if programs.is_empty() { counts.unknown = 1; }
    for program in programs {
        counts.compute += usize::from(program.stage == HwStage::Cs);
        counts.wave64 += usize::from(program.wave64);
        counts.vgprs = counts.vgprs.max(program.vgprs);
        match &program.io {
            darner_shader::native::StageIo::Cs(cs) => {
                counts.threads = counts.threads.max(cs.threads.iter().fold(1u64, |n, &m| n.saturating_mul(u64::from(m))));
                counts.lds = counts.lds.max(cs.lds_bytes());
            }
            darner_shader::native::StageIo::Ms(ms) => {
                counts.threads = counts.threads.max(u64::from(ms.threads));
                counts.lds = counts.lds.max(ms.lds_bytes);
            }
            _ => {}
        }
        for instruction in gfx10::decode(&program.code)? {
            counts.instructions += 1;
            let name = instruction.name();
            counts.unknown += usize::from(name.is_none());
            let writes = name.is_none_or(|n| n.contains("store") || n.contains("atomic"));
            match instruction.encoding {
                Encoding::Mubuf | Encoding::Mtbuf | Encoding::Smem
                | Encoding::Flat | Encoding::Global => {
                    if writes && name.is_none_or(|n| !n.contains("scratch")) {
                        counts.buffer += 1;
                        counts.address += usize::from(matches!(instruction.encoding, Encoding::Flat | Encoding::Global));
                    }
                }
                Encoding::Mimg if writes => counts.image += 1,
                Encoding::Sop1 if name.is_none_or(|n| matches!(n, "s_setpc_b64" | "s_swappc_b64")) => {
                    // Calls/jumps have effects this local instruction inventory
                    // does not resolve. Never classify them as known read-only.
                    counts.unknown += usize::from(name.is_some());
                }
                _ => {}
            }
        }
    }
    Ok(counts)
}

fn main() -> Result<(), Box<dyn Error>> {
    let directory = std::env::args_os().nth(1).ok_or("expected external container directory")?;
    let directory = std::fs::canonicalize(directory)?;
    let repository = std::fs::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))?;
    if directory.starts_with(repository) { return Err("containers must be outside the repository".into()); }
    let mut files = std::fs::read_dir(directory)?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "cdxil"))
        .collect::<Vec<_>>();
    files.sort();
    println!("hash,compute,instructions,buffer_writes,image_writes,address_writes,unknown,status,native_wave64,native_vgprs_max,native_threads_max,native_lds_bytes_max");
    for file in files {
        // Offline diagnostic only; cap accidental non-container inputs.
        if std::fs::metadata(&file)?.len() > 64 * 1024 * 1024 { return Err("input exceeds64MiB".into()); }
        let bytes = std::fs::read(&file)?;
        let hash = blake3::hash(&bytes).to_hex();
        match inspect(&bytes) {
            Ok(c) => println!("{},{},{},{},{},{},{},ok,{},{},{},{}", &hash[..16], c.compute, c.instructions, c.buffer, c.image, c.address, c.unknown,
                c.wave64, c.vgprs, c.threads, c.lds),
            Err(error) => {
                eprintln!("{}: {error}", &hash[..16]);
                println!("{},0,0,0,0,0,1,unreadable,0,0,0,0", &hash[..16]);
            }
        }
    }
    Ok(())
}
