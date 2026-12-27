//! ELF (Linux) and PE32+ (Windows) binary inspection and link-map verification
//! (replaces `scripts/check_linux_binary.py` and `scripts/check_windows_binary.py`).

use regex::Regex;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

const SYSTEM_DLLS: &[&str] = &[
    "advapi32.dll",
    "bcrypt.dll",
    "bcryptprimitives.dll",
    "crypt32.dll",
    "gdi32.dll",
    "iphlpapi.dll",
    "kernel32.dll",
    "msvcrt.dll",
    "ntdll.dll",
    "ole32.dll",
    "oleaut32.dll",
    "psapi.dll",
    "rpcrt4.dll",
    "secur32.dll",
    "shell32.dll",
    "shlwapi.dll",
    "ucrtbase.dll",
    "user32.dll",
    "userenv.dll",
    "version.dll",
    "ws2_32.dll",
];

pub fn parse_elf(
    header: &str,
    programs: &str,
    dynamic: &str,
    versions: &str,
    require_static: bool,
) -> Result<Value, String> {
    let machine_re = Regex::new(r"(?m)^\s*Machine:\s*(.+)$").unwrap();
    let machine = machine_re
        .captures(header)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().trim().to_owned())
        .ok_or("missing ELF header/program information")?;
    if !programs.contains("Program Headers:") {
        return Err("missing ELF header/program information".into());
    }
    let interp_re = Regex::new(r"(?m)^\s*INTERP\s").unwrap();
    let interpreter = interp_re.is_match(programs);
    let needed_re = Regex::new(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]").unwrap();
    let needed: Vec<String> = needed_re
        .captures_iter(dynamic)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_owned()))
        .collect();
    let glibc_re = Regex::new(r"GLIBC_(\d+(?:\.\d+)+)").unwrap();
    let mut glibc_set: BTreeSet<String> = glibc_re
        .captures_iter(versions)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_owned()))
        .collect();
    let mut glibc: Vec<String> = glibc_set.iter().cloned().collect();
    glibc_set.clear();
    glibc.sort_by_key(|v| {
        v.split('.')
            .map(|p| p.parse::<u32>().unwrap_or(0))
            .collect::<Vec<_>>()
    });
    let is_static = !interpreter && needed.is_empty() && !versions.contains("GLIBC_");
    if require_static && !is_static {
        return Err(
            "static Linux candidate has an interpreter, shared dependencies or GLIBC references"
                .into(),
        );
    }
    let floor = glibc.last().cloned();
    Ok(json!({
        "elf_machine": machine,
        "static_verified": is_static,
        "has_interpreter": interpreter,
        "needed_libraries": needed,
        "glibc_versions": glibc,
        "glibc_symbol_floor": floor,
    }))
}

pub fn inspect_linux_binary(binary: &Path, require_static: bool) -> Result<Value, String> {
    let data = fs::read(binary).map_err(|e| format!("read {}: {e}", binary.display()))?;
    if data.len() < 4 || &data[..4] != b"\x7fELF" {
        return Err("Linux candidate is not an ELF executable".into());
    }
    let mut reports = Vec::with_capacity(4);
    for flag in ["-hW", "-lW", "-dW", "--version-info"] {
        let out = Command::new("readelf")
            .args([flag, &binary.display().to_string()])
            .env("LC_ALL", "C")
            .output()
            .map_err(|e| format!("readelf {flag}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "readelf {flag} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        reports.push(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    parse_elf(
        &reports[0],
        &reports[1],
        &reports[2],
        &reports[3],
        require_static,
    )
}

pub fn check_musl_link_map(text: &str) -> Result<Value, String> {
    let libgcc = Regex::new(r"\blibgcc(?:_eh)?\.a\(").unwrap();
    if libgcc.is_match(text) {
        return Err(
            "GNU libgcc archive contributed code; audit its runtime license before distribution"
                .into(),
        );
    }
    for archive in ["libc.a", "libunwind.a"] {
        let pat = format!(
            r"/rustlib/[^\s]+/lib/self-contained/{}\(",
            regex::escape(archive)
        );
        if !Regex::new(&pat).unwrap().is_match(text) {
            return Err(format!(
                "missing Rust self-contained {archive} contribution in link map"
            ));
        }
    }
    Ok(json!({
        "libc": "Rust self-contained musl",
        "unwinder": "Rust self-contained LLVM libunwind",
        "gnu_libgcc_archive_contribution": false,
    }))
}

fn normalize_arch(value: Option<&str>) -> Option<String> {
    let v = value?.to_ascii_lowercase();
    let mapped = match v.as_str() {
        "aarch64" | "arm64" => "aarch64",
        "amd64" | "x64" | "x86_64" | "advanced micro devices x86-64" => "x86_64",
        other => other,
    };
    Some(mapped.to_owned())
}

pub fn execution_context(
    mode: &str,
    runtime_arch: &str,
    elf_machine: Option<&str>,
    host_arch: Option<&str>,
    emulator: Option<&str>,
) -> Result<Value, String> {
    let host = normalize_arch(host_arch);
    let runtime = normalize_arch(Some(runtime_arch));
    let binary = normalize_arch(elf_machine);
    if !matches!(mode, "native" | "emulated" | "unknown") {
        return Err("unsupported execution mode".into());
    }
    if mode == "native"
        && (host.is_none()
            || emulator.is_some()
            || host != runtime
            || (binary.is_some() && binary != host))
    {
        return Err(
            "native execution requires matching declared host, runtime and ELF architecture, without emulator"
                .into(),
        );
    }
    if mode == "emulated" && (host.is_none() || emulator.is_none()) {
        return Err(
            "emulated execution requires the actual host architecture and emulator declaration"
                .into(),
        );
    }
    Ok(json!({
        "mode": mode,
        "host_architecture": host,
        "runtime_architecture": runtime,
        "binary_architecture": binary,
        "emulator": emulator,
        "mode_source": "caller declaration",
    }))
}

fn read_u16(data: &[u8], off: usize) -> Result<u16, String> {
    let slice: [u8; 2] = data
        .get(off..off + 2)
        .ok_or("truncated PE structure")?
        .try_into()
        .unwrap();
    Ok(u16::from_le_bytes(slice))
}

fn read_u32(data: &[u8], off: usize) -> Result<u32, String> {
    let slice: [u8; 4] = data
        .get(off..off + 4)
        .ok_or("truncated PE structure")?
        .try_into()
        .unwrap();
    Ok(u32::from_le_bytes(slice))
}

fn read_u64(data: &[u8], off: usize) -> Result<u64, String> {
    let slice: [u8; 8] = data
        .get(off..off + 8)
        .ok_or("truncated PE structure")?
        .try_into()
        .unwrap();
    Ok(u64::from_le_bytes(slice))
}

pub fn inspect_windows_binary(path: &Path) -> Result<Value, String> {
    let data = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if data.len() < 0x40 || &data[..2] != b"MZ" {
        return Err("not a Windows PE executable".into());
    }
    let pe = read_u32(&data, 0x3c)? as usize;
    if data.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err("invalid PE signature".into());
    }
    let machine = read_u16(&data, pe + 4)?;
    let sections = read_u16(&data, pe + 6)? as usize;
    let optional_size = read_u16(&data, pe + 20)? as usize;
    let characteristics = read_u16(&data, pe + 22)?;
    let optional = pe + 24;
    let magic = read_u16(&data, optional)?;
    if magic != 0x20b
        || !matches!(machine, 0x8664 | 0xaa64)
        || (characteristics & 2) == 0
        || (characteristics & 0x2000) != 0
    {
        return Err("expected a 64-bit Windows executable".into());
    }
    if optional_size < 112 || optional + optional_size > data.len() || !(1..=96).contains(&sections)
    {
        return Err("invalid PE header size or section count".into());
    }
    let image_base = read_u64(&data, optional + 24)?;
    let directory_count = read_u32(&data, optional + 108)? as usize;
    if directory_count > 16 || 112 + 8 * directory_count > optional_size {
        return Err("invalid PE data directories".into());
    }

    let mut ranges: Vec<(u64, u64, u64)> = Vec::with_capacity(sections);
    let headers_end = (optional + optional_size + sections * 40) as u64;
    for idx in 0..sections {
        let sec = optional + optional_size + idx * 40;
        if sec + 40 > data.len() {
            return Err("truncated PE structure".into());
        }
        let virt = read_u32(&data, sec + 12)? as u64;
        let raw_size = read_u32(&data, sec + 16)? as u64;
        let raw = read_u32(&data, sec + 20)? as u64;
        if raw_size > 0 && (raw + raw_size > data.len() as u64 || raw < headers_end) {
            return Err("invalid PE section bounds".into());
        }
        ranges.push((virt, raw_size, raw));
    }

    let rva_to_off = |rva: u64, len: u64| -> Result<usize, String> {
        let mut found: Option<usize> = None;
        for &(virt, size, raw) in &ranges {
            if rva >= virt && rva.saturating_add(len) <= virt.saturating_add(size) {
                if found.is_some() {
                    return Err("PE RVA is unmapped or ambiguous".into());
                }
                found = Some((raw + (rva - virt)) as usize);
            }
        }
        found.ok_or_else(|| "PE RVA is unmapped or ambiguous".into())
    };

    let dll_re = Regex::new(r"^[a-z0-9_.-]+\.dll$").unwrap();
    let dll_name = |rva: u64| -> Result<String, String> {
        let mut bytes = Vec::new();
        for i in 0..256u64 {
            let off = rva_to_off(rva + i, 1)?;
            let b = *data.get(off).ok_or("truncated PE structure")?;
            if b == 0 {
                let s = String::from_utf8(bytes)
                    .map_err(|_| "invalid PE DLL name".to_owned())?
                    .to_ascii_lowercase();
                if !s.is_ascii() || !dll_re.is_match(&s) {
                    return Err("invalid or redirected PE DLL name".into());
                }
                return Ok(s);
            }
            bytes.push(b);
        }
        Err("unterminated PE DLL name".into())
    };

    let read_imports =
        |dir_idx: usize, width: usize, delayed: bool| -> Result<Vec<String>, String> {
            if dir_idx >= directory_count {
                return Ok(Vec::new());
            }
            let rva = read_u32(&data, optional + 112 + dir_idx * 8)? as u64;
            let size = read_u32(&data, optional + 112 + dir_idx * 8 + 4)? as usize;
            if rva == 0 && size == 0 {
                return Ok(Vec::new());
            }
            if rva == 0 || size < width || size > 1024 * 1024 {
                return Err("invalid PE import directory".into());
            }
            let _ = rva_to_off(rva, size as u64)?;
            let mut names = BTreeSet::new();
            let mut cursor = 0usize;
            while cursor + width <= size {
                let off = rva_to_off(rva + cursor as u64, width as u64)?;
                let count = width / 4;
                let mut fields = Vec::with_capacity(count);
                for k in 0..count {
                    fields.push(read_u32(&data, off + k * 4)?);
                }
                if fields.iter().all(|&v| v == 0) {
                    return Ok(names.into_iter().collect());
                }
                let name_rva = if delayed {
                    if !matches!(fields[0], 0 | 1) {
                        return Err("invalid delay-import attributes".into());
                    }
                    if fields[0] == 1 {
                        fields[1] as u64
                    } else {
                        (fields[1] as u64)
                            .checked_sub(image_base)
                            .ok_or("invalid delay-import attributes")?
                    }
                } else {
                    fields[3] as u64
                };
                names.insert(dll_name(name_rva)?);
                cursor += width;
            }
            Err("unterminated PE import directory".into())
        };

    let direct = read_imports(1, 20, false)?;
    let delayed = read_imports(13, 32, true)?;
    if direct.is_empty() {
        return Err("Windows candidate has no normal imports".into());
    }
    let api_ms_re = Regex::new(r"^api-ms-win-(core|crt)-[a-z0-9-]+\.dll$").unwrap();
    let mut deps: BTreeSet<String> = direct.iter().cloned().collect();
    deps.extend(delayed.iter().cloned());
    let external: Vec<String> = deps
        .into_iter()
        .filter(|n| !SYSTEM_DLLS.contains(&n.as_str()) && !api_ms_re.is_match(n))
        .collect();
    if !external.is_empty() {
        return Err(format!(
            "Windows candidate requires unbundled non-system DLLs: {}",
            external.join(", ")
        ));
    }
    let subsystem = read_u16(&data, optional + 68)?;
    if subsystem != 3 {
        return Err("expected a Windows console executable".into());
    }
    Ok(json!({
        "format": "PE32+",
        "machine": if machine == 0x8664 { "x86_64" } else { "aarch64" },
        "subsystem": subsystem,
        "imports": direct,
        "delay_imports": delayed,
        "additional_dlls": external,
        "scope": "declared PE imports only; dynamic LoadLibrary and clean Windows remain separate checks",
    }))
}

pub fn check_windows_gnu_link_map(text: &str) -> Result<Value, String> {
    let re = Regex::new(r"(?m)^(/[^\n]+?\.a)\(").unwrap();
    let archives: BTreeSet<String> = re
        .captures_iter(text)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_owned()))
        .collect();
    for req in ["libmingw32.a", "libmingwex.a", "libgcc.a", "libgcc_eh.a"] {
        let suffix = format!("/{req}");
        if !archives.iter().any(|p| p.ends_with(&suffix)) {
            return Err(format!("missing Windows GNU runtime contribution: {req}"));
        }
    }
    for p in &archives {
        if (p.ends_with("/libgcc.a") || p.ends_with("/libgcc_eh.a"))
            && !p.contains("/x86_64-w64-mingw32/14-posix/")
        {
            return Err("Windows GNU runtime packet is reviewed for GCC 14 POSIX".into());
        }
    }
    Ok(json!({
        "crt": "MinGW-w64 12.0.0 (build environment declaration)",
        "gcc": "14.2.0 (build environment declaration)",
        "contributing_archives": archives.into_iter().collect::<Vec<_>>(),
        "scope": "exact link map plus recorded build-tool versions; not inferred from DLL absence",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elf_static_and_link_map_checks() {
        let ok = parse_elf(
            "  Machine: Advanced Micro Devices X86-64\n",
            "Program Headers:\n  LOAD 0x0\n",
            "",
            "",
            true,
        )
        .unwrap();
        assert_eq!(ok["static_verified"].as_bool(), Some(true));

        let bad = parse_elf(
            "  Machine: Advanced Micro Devices X86-64\n",
            "Program Headers:\n  INTERP /lib64/ld-linux.so.2\n",
            " (NEEDED) Shared library: [libc.so.6]\n",
            "GLIBC_2.34",
            true,
        );
        assert!(bad.is_err());

        let map = "/usr/lib/rustlib/x86_64-unknown-linux-musl/lib/self-contained/libc.a(foo.o)\n/usr/lib/rustlib/x86_64-unknown-linux-musl/lib/self-contained/libunwind.a(bar.o)\n";
        assert!(check_musl_link_map(map).is_ok());
        assert!(check_musl_link_map("libgcc_eh.a(x.o)").is_err());
    }

    #[test]
    fn execution_context_enforces_arch_match() {
        assert!(execution_context(
            "native",
            "x86_64",
            Some("Advanced Micro Devices X86-64"),
            Some("amd64"),
            None
        )
        .is_ok());
        assert!(execution_context("native", "x86_64", None, Some("arm64"), None).is_err());
        assert!(execution_context("emulated", "x86_64", None, Some("arm64"), Some("qemu")).is_ok());
    }
}
