//! Embeds the Weftleaf application icon into the Windows executable.
//!
//! GPUI's Windows backend loads the window/taskbar icon from the executable's
//! icon resource with ordinal ID 1, so we turn `assets/weftleaf.ico` into a
//! compiled resource (`.res`) and hand it to the MSVC linker. The `.res`
//! format is written directly to avoid depending on `rc.exe` being on PATH.

use std::env;
use std::fs;
use std::path::PathBuf;

const ICON_PATH: &str = "assets/weftleaf.ico";
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;

fn main() {
    println!("cargo:rerun-if-changed={ICON_PATH}");
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" || target_env != "msvc" {
        return;
    }

    let ico = match fs::read(ICON_PATH) {
        Ok(bytes) => bytes,
        Err(err) => {
            println!("cargo:warning=skip icon embedding, cannot read {ICON_PATH}: {err}");
            return;
        }
    };
    let res = match build_res(&ico) {
        Ok(res) => res,
        Err(err) => {
            println!("cargo:warning=skip icon embedding, invalid {ICON_PATH}: {err}");
            return;
        }
    };

    let Some(out_dir) = env::var_os("OUT_DIR").map(PathBuf::from) else {
        println!("cargo:warning=skip icon embedding, OUT_DIR not set");
        return;
    };
    let res_path = out_dir.join("weftleaf-icon.res");
    if let Err(err) = fs::write(&res_path, res) {
        println!("cargo:warning=skip icon embedding, cannot write .res: {err}");
        return;
    }
    println!("cargo:rustc-link-arg-bin=weftleaf={}", res_path.display());
}

struct IcoEntry<'a> {
    width: u8,
    height: u8,
    color_count: u8,
    planes: u16,
    bit_count: u16,
    data: &'a [u8],
}

fn read_u16(b: &[u8], at: usize) -> Result<u16, String> {
    b.get(at..at + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| format!("truncated at {at}"))
}

fn read_u32(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| format!("truncated at {at}"))
}

fn parse_ico(ico: &[u8]) -> Result<Vec<IcoEntry<'_>>, String> {
    if read_u16(ico, 0)? != 0 || read_u16(ico, 2)? != 1 {
        return Err("not an ICO file".into());
    }
    let count = read_u16(ico, 4)? as usize;
    if count == 0 {
        return Err("ICO has no images".into());
    }
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let base = 6 + i * 16;
        let header = ico.get(base..base + 16).ok_or("truncated directory")?;
        let size = read_u32(ico, base + 8)? as usize;
        let offset = read_u32(ico, base + 12)? as usize;
        let data = ico
            .get(offset..offset.checked_add(size).ok_or("overflow")?)
            .ok_or("image data out of range")?;
        entries.push(IcoEntry {
            width: header[0],
            height: header[1],
            color_count: header[2],
            planes: read_u16(ico, base + 4)?,
            bit_count: read_u16(ico, base + 6)?,
            data,
        });
    }
    Ok(entries)
}

fn push_resource(out: &mut Vec<u8>, res_type: u16, name: u16, flags: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&[0xFF, 0xFF]);
    out.extend_from_slice(&res_type.to_le_bytes());
    out.extend_from_slice(&[0xFF, 0xFF]);
    out.extend_from_slice(&name.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&flags.to_le_bytes()); // MemoryFlags
    out.extend_from_slice(&0x0409u16.to_le_bytes()); // LanguageId: en-US
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

fn build_res(ico: &[u8]) -> Result<Vec<u8>, String> {
    let entries = parse_ico(ico)?;
    let mut out = Vec::new();
    // Leading empty resource marks a 32-bit .res file.
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes());
    out.extend_from_slice(&[0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0]);
    out.extend_from_slice(&[0u8; 16]);

    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    for (i, e) in entries.iter().enumerate() {
        let id = (i + 1) as u16;
        push_resource(&mut out, RT_ICON, id, 0x1010, e.data);
        group.extend_from_slice(&[e.width, e.height, e.color_count, 0]);
        group.extend_from_slice(&e.planes.to_le_bytes());
        group.extend_from_slice(&e.bit_count.to_le_bytes());
        group.extend_from_slice(&(e.data.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    push_resource(&mut out, RT_GROUP_ICON, 1, 0x1030, &group);
    Ok(out)
}
