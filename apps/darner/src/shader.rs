//! Survey shader containers: bitcode, console additions and native code.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Result;
use darner_archive::sgd5;
use darner_shader::gfx10::{self, Instruction};
use darner_shader::{Container, DxilProgram, FourCC, HwStage, ShaderError, native_programs};

/// Files above this size are skipped (read whole into memory for now).
pub(crate) const MAX_FILE: u64 = 2 << 30;

/// A shader container in a file: as is, or packed in an SGD5 record.
pub(crate) enum Source<'a> {
    Raw { offset: usize, data: &'a [u8] },
    Packed(sgd5::Record<'a>),
}

impl Source<'_> {
    /// The container bytes; `None` if a packed record is corrupt.
    pub(crate) fn bytes(&self) -> Option<Cow<'_, [u8]>> {
        match self {
            Source::Raw { data, .. } => Some(Cow::Borrowed(data)),
            Source::Packed(r) => r.unpack().map(Cow::Owned),
        }
    }

    pub(crate) fn label(&self) -> String {
        match self {
            Source::Raw { offset, .. } => format!("@{offset:#x}"),
            Source::Packed(r) => format!("@{:#x} {}", r.offset, r.name.unwrap_or("?")),
        }
    }
}

/// The packed records of SGD5 data, and every container stored as is (the
/// executable keeps some records uncompressed), found by its magic.
pub(crate) fn sources(data: &[u8]) -> Vec<Source<'_>> {
    let mut out: Vec<Source<'_>> = Vec::new();
    if sgd5::is_sgd5(data) {
        out.extend(sgd5::records(data).map(Source::Packed));
    }
    // Exactly the bytes the parser checked: what follows a container is not
    // part of it (nor of its hash).
    let raw = memchr::memmem::find_iter(data, b"DXBC").filter_map(|offset| {
        let size = Container::parse(&data[offset..]).ok()?.size;
        Some(Source::Raw {
            offset,
            data: &data[offset..offset + size],
        })
    });
    out.extend(raw);
    out
}

#[derive(Default)]
struct Totals {
    containers: usize,
    with_dxil_part: usize,
    with_bitcode: usize,
    standard_layout: usize,
    xdat: usize,
    xbop: usize,
    kinds: BTreeMap<String, usize>,
    with_native: usize,
    native_stages: BTreeMap<HwStage, usize>,
    native_errors: BTreeMap<String, usize>,
    decoded: usize,
    instructions: usize,
    unnamed: BTreeMap<String, usize>,
    decode_errors: BTreeMap<&'static str, usize>,
    files_with_shaders: usize,
}

#[derive(Default, Clone, Debug)]
pub struct Options {
    pub verbose: bool,
    pub disasm: bool,
    pub filter_hash: Option<String>,
    pub filter_name: Option<String>,
    pub out: Option<PathBuf>,
}

fn split_patterns(raw: Option<&str>, strip_hex_prefix: bool) -> Vec<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(|s| {
            let t = s.trim().to_ascii_lowercase();
            if strip_hex_prefix {
                t.strip_prefix("0x").unwrap_or(&t).to_owned()
            } else {
                t
            }
        })
        .filter(|s| !s.is_empty())
        .collect()
}

fn sanitize_filename(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(96));
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
        if out.len() >= 96 {
            break;
        }
    }
    if out.is_empty() {
        "unnamed".to_owned()
    } else {
        out
    }
}

pub fn run(paths: Vec<PathBuf>, opts: Options) -> Result<()> {
    let paths = crate::default_paths(paths)?;
    let hash_filters = split_patterns(opts.filter_hash.as_deref(), true);
    let name_filters = split_patterns(opts.filter_name.as_deref(), false);
    if let Some(ref out_dir) = opts.out {
        std::fs::create_dir_all(out_dir)?;
    }
    let mut t = Totals::default();
    let mut written_files = 0usize;
    for root in &paths {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if entry.metadata().map(|m| m.len()).unwrap_or(0) > MAX_FILE {
                eprintln!("skipping large file {}", path.display());
                continue;
            }
            let Ok(data) = std::fs::read(path) else {
                continue;
            };
            let mut found_here = 0;
            for source in sources(&data) {
                // Fast pre-filter on SGD5 record name before unpacking/decoding when `--filter-name` is set.
                let label = source.label();
                if !name_filters.is_empty() {
                    let label_lc = label.to_ascii_lowercase();
                    if !name_filters.iter().any(|pat| label_lc.contains(pat)) {
                        continue;
                    }
                }
                let Some(bytes) = source.bytes() else {
                    eprintln!("corrupt record {}{}", path.display(), label);
                    continue;
                };
                let Ok(container) = Container::parse(&bytes) else {
                    continue;
                };
                let container_hash = blake3::hash(&bytes).to_hex().as_str()[..16].to_owned();
                let container_hash_hit = hash_filters.is_empty()
                    || hash_filters.iter().any(|pat| container_hash.contains(pat));

                let dxil = container.part(FourCC::DXIL);
                // If `--filter-hash` didn't match the BLAKE3 container hash, check GFX10 FNV-1a code keys
                // before doing full disassembly so scanning large RPF archives stays fast.
                let parsed_native = dxil.map(|p| native_programs(p.data));
                if !container_hash_hit {
                    let fnv_hit = matches!(
                        &parsed_native,
                        Some(Ok(programs))
                            if programs.iter().any(|n| {
                                let k = format!("{:016x}", darner_shader::emit::code_key(&n.code));
                                hash_filters.iter().any(|pat| k.contains(pat))
                            })
                    );
                    if !fnv_hit {
                        continue;
                    }
                }

                found_here += 1;
                t.containers += 1;
                t.with_dxil_part += usize::from(dxil.is_some());
                let program = dxil.and_then(|p| DxilProgram::parse(p.data).ok());
                let mut listing = Vec::new();
                // Independent of the bitcode: titles may strip it.
                let native = match parsed_native {
                    Some(Ok(programs)) if !programs.is_empty() => {
                        t.with_native += 1;
                        let mut list = Vec::new();
                        for n in &programs {
                            *t.native_stages.entry(n.stage).or_default() += 1;
                            list.push(format!("{:?} {} B", n.stage, n.code.len()));
                            match gfx10::decode(&n.code) {
                                Ok(insts) => {
                                    t.decoded += 1;
                                    t.instructions += insts.len();
                                    for i in insts.iter().filter(|i| i.name().is_none()) {
                                        let key = format!("{:?} {:#x}", i.encoding, i.opcode);
                                        *t.unnamed.entry(key).or_default() += 1;
                                    }
                                    if opts.disasm {
                                        // What a rule that replaces code is keyed by.
                                        listing.push(format!(
                                            "    stage {:?}, code {} B, FNV-1a {:#018x}, container_hash {}",
                                            n.stage,
                                            n.code.len(),
                                            darner_shader::emit::code_key(&n.code),
                                            container_hash,
                                        ));
                                        listing
                                            .extend(n.layout.iter().map(|p| format!("    {p:?}")));
                                        listing.extend(n.used.iter().map(|u| format!("    {u:?}")));
                                        listing.extend(
                                            insts.iter().map(|i| format_instruction(i, n.wave64)),
                                        );
                                    }
                                }
                                Err(e) => {
                                    let reason = match e {
                                        ShaderError::Isa { reason, .. } => reason,
                                        _ => "other",
                                    };
                                    *t.decode_errors.entry(reason).or_default() += 1;
                                    list.push(format!("({e})"));
                                }
                            }
                        }
                        format!(", native {}", list.join(" "))
                    }
                    Some(Err(e)) => {
                        *t.native_errors.entry(e.to_string()).or_default() += 1;
                        format!(", native: {e}")
                    }
                    _ => String::new(),
                };
                let line = match &program {
                    Some(p) => {
                        t.with_bitcode += 1;
                        let x = p.xbox_extras();
                        t.standard_layout += usize::from(p.is_standard_layout());
                        t.xdat += usize::from(x.xdat);
                        t.xbop += usize::from(x.xbop);
                        *t.kinds.entry(format!("{:?}", p.kind)).or_default() += 1;
                        format!(
                            "[{}] {:?} sm{}.{} bitcode {} B, xdat {}, xbop {}",
                            container_hash,
                            p.kind,
                            p.shader_model.0,
                            p.shader_model.1,
                            p.bitcode.len(),
                            x.xdat,
                            x.xbop
                        )
                    }
                    None => format!("[{container_hash}] no parsable DXIL program"),
                } + &native;
                if let Some(ref out_dir) = opts.out {
                    let rec_name = match &source {
                        Source::Packed(r) => r.name.unwrap_or("unnamed"),
                        Source::Raw { .. } => "raw",
                    };
                    let fname = format!("{}_{}.asm", container_hash, sanitize_filename(rec_name));
                    let out_path = out_dir.join(&fname);
                    let mut text = format!("; {}{}: {line}\n", path.display(), label);
                    for l in &listing {
                        text.push_str(l);
                        text.push('\n');
                    }
                    std::fs::write(&out_path, text)?;
                    written_files += 1;
                    println!("wrote {} ({}{})", out_path.display(), path.display(), label);
                } else if opts.verbose {
                    println!("{}{}: {line}", path.display(), label);
                    for l in &listing {
                        println!("{l}");
                    }
                }
            }
            t.files_with_shaders += usize::from(found_here > 0);
        }
    }
    if opts.out.is_some() {
        println!("disassembly files      {written_files}");
    }
    println!(
        "containers found       {} (in {} files)",
        t.containers, t.files_with_shaders
    );
    println!("  with DXIL part       {}", t.with_dxil_part);
    println!("  with LLVM bitcode    {}", t.with_bitcode);
    println!("  PC-standard layout   {}", t.standard_layout);
    println!("  XDAT prefix          {}", t.xdat);
    println!("  xbop trailer         {}", t.xbop);
    for (k, n) in &t.kinds {
        println!("  {k:<20} {n}");
    }
    println!("  with native code     {}", t.with_native);
    for (stage, n) in &t.native_stages {
        println!("    {:<18} {n}", format!("{stage:?}"));
    }
    for (e, n) in &t.native_errors {
        println!("  native unreadable    {n}: {e}");
    }
    if t.with_native > 0 {
        println!(
            "  decoded programs     {} ({} instructions)",
            t.decoded, t.instructions
        );
        for (e, n) in &t.decode_errors {
            println!("  decode failed        {n}: {e}");
        }
        let mut unnamed: Vec<_> = t.unnamed.iter().collect();
        unnamed.sort_by_key(|&(_, n)| std::cmp::Reverse(*n));
        for (op, n) in unnamed.iter().take(10) {
            println!("  opcode not in table  {op} x{n}");
        }
    }
    if t.containers == 0 {
        println!("(none found: shaders may sit in compressed or encrypted archives)");
    }
    Ok(())
}

fn format_instruction(i: &Instruction, wave64: bool) -> String {
    let words: Vec<_> = i.words.iter().map(|w| format!("{w:08X}")).collect();
    let text = match i.name() {
        Some(_) => i.text(wave64),
        None => format!("<{:?} {:#x}>", i.encoding, i.opcode),
    };
    format!("    {:06x}: {:<44} {text}", i.offset, words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_filter_patterns_and_sanitizes_filenames() {
        assert_eq!(
            split_patterns(Some("0x2561AF95, cad2edef , "), true),
            vec!["2561af95", "cad2edef"]
        );
        assert_eq!(
            split_patterns(Some("TL_PS_PBR_MATERIAL_HAZE, CS_Transmission"), false),
            vec!["tl_ps_pbr_material_haze", "cs_transmission"]
        );
        assert_eq!(
            sanitize_filename("water_shading:CS_Transmission/0"),
            "water_shading_CS_Transmission_0"
        );
        assert_eq!(sanitize_filename(""), "unnamed");
    }
}
