//! CLI for creating, applying, and inspecting `ocpatch-v1` / `rnpatch-v1` binary delta patches.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use update_delta::{
    DiffOptions, Entry, PatchFormat, apply_patch, create_patch, inspect_patch, reheader_patch,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("update-delta: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else {
        return Err(usage());
    };
    match cmd.as_str() {
        "diff" => run_diff(args.collect()),
        "reheader" => run_reheader(args.collect()),
        "apply" => run_apply(args.collect()),
        "inspect" => run_inspect(args.collect()),
        "-h" | "--help" => {
            println!("{}", usage());
            Ok(())
        }
        other => Err(format!("unknown subcommand '{other}'\n{}", usage())),
    }
}

fn usage() -> String {
    concat!(
        "usage:\n",
        "  update-delta diff <old-dir> <new-dir> <out.ocpatch> [--format ocpatch-v1|rnpatch-v1] [--from-sha256 <hex>] [--to-sha256 <hex>] [--level <1..22>] [--zstd-threads <n>] [--partitions <n>] [--chunk-mb <n|none>]\n",
        "  update-delta reheader <in.ocpatch> <out.ocpatch> [--from-sha256 <hex>] [--to-sha256 <hex>]\n",
        "  update-delta apply <base-dir> <patch.ocpatch> <out-dir> [--expect-from-sha256 <hex>] [--expect-to-sha256 <hex>]\n",
        "  update-delta inspect <patch.ocpatch>",
    )
    .to_owned()
}

fn run_diff(args: Vec<String>) -> Result<(), String> {
    let mut pos = Vec::new();
    let mut opts = DiffOptions::ocpatch_v1();
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--format" => {
                let raw = next_val(&mut it, "--format")?;
                opts.format = PatchFormat::from_format_name(&raw).ok_or_else(|| {
                    format!("--format expects ocpatch-v1 or rnpatch-v1, got '{raw}'")
                })?;
            }
            "--from-sha256" => opts.from_sha256 = Some(next_val(&mut it, "--from-sha256")?),
            "--to-sha256" => opts.to_sha256 = Some(next_val(&mut it, "--to-sha256")?),
            "--level" => {
                let level: i32 = next_val(&mut it, "--level")?
                    .parse()
                    .map_err(|_| "--level expects an integer in 1..=22".to_owned())?;
                if !(1..=22).contains(&level) {
                    return Err("--level must be between 1 and 22".to_owned());
                }
                opts.zstd_level = level;
            }
            "--zstd-threads" => {
                let n: u32 = next_val(&mut it, "--zstd-threads")?
                    .parse()
                    .map_err(|_| "--zstd-threads expects an integer in 1..=64".to_owned())?;
                if !(1..=64).contains(&n) {
                    return Err("--zstd-threads must be between 1 and 64".to_owned());
                }
                opts.zstd_threads = Some(n);
            }
            "--partitions" => {
                opts.sort_partitions = next_val(&mut it, "--partitions")?
                    .parse()
                    .map_err(|_| "--partitions expects a positive integer".to_owned())?;
            }
            "--chunk-mb" => {
                let val = next_val(&mut it, "--chunk-mb")?;
                opts.scan_chunk_size = if val == "none" {
                    None
                } else {
                    let mb: usize = val
                        .parse()
                        .map_err(|_| "--chunk-mb expects an integer or 'none'".to_owned())?;
                    Some(mb.saturating_mul(1024 * 1024))
                };
            }
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            other => pos.push(PathBuf::from(other)),
        }
    }
    if pos.len() != 3 {
        return Err(usage());
    }
    let started = Instant::now();
    let stats = create_patch(&pos[0], &pos[1], &pos[2], &opts)?;
    let elapsed = started.elapsed().as_secs_f64();
    println!(
        "diff ok in {elapsed:.2}s: patch={} bytes sha256={} raw_payload={} bytes (copied={} patched={} replaced={} symlinks={})",
        stats.patch_file_bytes,
        stats.patch_sha256,
        stats.raw_payload_bytes,
        stats.copied_files,
        stats.patched_files,
        stats.replaced_files,
        stats.symlinks,
    );
    Ok(())
}

fn run_reheader(args: Vec<String>) -> Result<(), String> {
    let mut pos = Vec::new();
    let mut from_sha256: Option<String> = None;
    let mut to_sha256: Option<String> = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--from-sha256" => from_sha256 = Some(next_val(&mut it, "--from-sha256")?),
            "--to-sha256" => to_sha256 = Some(next_val(&mut it, "--to-sha256")?),
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            other => pos.push(PathBuf::from(other)),
        }
    }
    if pos.len() != 2 {
        return Err(usage());
    }
    let from_sha256 = from_sha256.ok_or_else(|| "reheader requires --from-sha256".to_owned())?;
    let to_sha256 = to_sha256.ok_or_else(|| "reheader requires --to-sha256".to_owned())?;
    let stats = reheader_patch(&pos[0], &pos[1], from_sha256, to_sha256)?;
    println!(
        "reheader ok: patch={} bytes sha256={}",
        stats.patch_file_bytes, stats.patch_sha256
    );
    Ok(())
}

fn run_apply(args: Vec<String>) -> Result<(), String> {
    let mut pos = Vec::new();
    let mut expect_from: Option<String> = None;
    let mut expect_to: Option<String> = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--expect-from-sha256" => {
                expect_from = Some(next_val(&mut it, "--expect-from-sha256")?)
            }
            "--expect-to-sha256" => expect_to = Some(next_val(&mut it, "--expect-to-sha256")?),
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            other => pos.push(PathBuf::from(other)),
        }
    }
    if pos.len() != 3 {
        return Err(usage());
    }
    let started = Instant::now();
    let stats = apply_patch(
        &pos[0],
        &pos[1],
        &pos[2],
        expect_from.as_deref(),
        expect_to.as_deref(),
        None,
    )?;
    let elapsed = started.elapsed().as_secs_f64();
    println!(
        "apply ok in {elapsed:.2}s: copied={} cloned={} patched={} replaced={} symlinks={} written={} total={} cow_reused={} bytes",
        stats.copied_files,
        stats.cloned_files,
        stats.patched_files,
        stats.replaced_files,
        stats.symlinks,
        stats.written_bytes,
        stats.total_bytes,
        stats.cow_reused_bytes,
    );
    Ok(())
}

fn run_inspect(args: Vec<String>) -> Result<(), String> {
    if args.len() != 1 {
        return Err(usage());
    }
    let manifest = inspect_patch(&PathBuf::from(&args[0]))?;
    let dirs = manifest.dirs.len();
    let (mut copied, mut patched, mut replaced, mut symlinks) = (0usize, 0, 0, 0);
    for entry in &manifest.entries {
        match entry {
            Entry::Copy { .. } => copied += 1,
            Entry::Patch { .. } => patched += 1,
            Entry::Replace { .. } => replaced += 1,
            Entry::Symlink { .. } => symlinks += 1,
        }
    }
    println!(
        "format={} from_sha256={} to_sha256={} entries={} (dirs={} copied={} patched={} replaced={} symlinks={})",
        manifest.format,
        manifest.from_sha256.as_deref().unwrap_or("<none>"),
        manifest.to_sha256.as_deref().unwrap_or("<none>"),
        manifest.entries.len(),
        dirs,
        copied,
        patched,
        replaced,
        symlinks,
    );
    Ok(())
}

fn next_val(it: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    it.next().ok_or_else(|| format!("{flag} requires a value"))
}
