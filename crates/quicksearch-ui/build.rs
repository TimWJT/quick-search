//! Embeds `app.manifest` (common controls v6, per-monitor DPI, asInvoker) with the linker, so
//! no resource compiler is needed. Also turns `assets/app.ico` into a `.res` file the linker
//! takes as is, so Explorer, Start search and the taskbar show the app's icon for the exe.
//! And reads `assets/update-key.pub` if present so the built-in updater can verify signed
//! GitHub releases.

use std::path::Path;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let dir = Path::new(&manifest_dir);
    println!("cargo:rerun-if-changed=app.manifest");

    let key_path = dir.join("..").join("..").join("assets").join("update-key.pub");
    println!("cargo:rerun-if-changed={}", key_path.display());
    let key = std::fs::read_to_string(&key_path).map(|s| s.trim().to_owned()).unwrap_or_default();
    println!("cargo:rustc-env=QUICKSEARCH_UPDATE_KEY={key}");

    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let manifest = dir.join("app.manifest");
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());

        let ico_path = dir.join("..").join("..").join("assets").join("app.ico");
        println!("cargo:rerun-if-changed={}", ico_path.display());
        if let Ok(ico) = std::fs::read(&ico_path)
            && let Some(res) = icon_res(&ico)
        {
            let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("app-icon.res");
            std::fs::write(&out, res).unwrap();
            println!("cargo:rustc-link-arg-bins={}", out.display());
        }
    }
}

/// One entry of a `.res` file: header (numeric type and name), then the data, both padded to 4 bytes.
fn res_entry(out: &mut Vec<u8>, kind: u16, name: u16, flags: u16, data: &[u8]) {
    let u16s = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_le_bytes());
    let u32s = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
    u32s(out, data.len() as u32);
    u32s(out, 32); // header size
    u16s(out, 0xFFFF);
    u16s(out, kind);
    u16s(out, 0xFFFF);
    u16s(out, name);
    u32s(out, 0); // data version
    u16s(out, flags);
    u16s(out, 0x0409); // language: English (US)
    u32s(out, 0); // version
    u32s(out, 0); // characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// `.ico` file → `.res` with each image as an RT_ICON and one RT_GROUP_ICON (id 1, the exe's icon).
fn icon_res(ico: &[u8]) -> Option<Vec<u8>> {
    let rd16 = |o: usize| Some(u16::from_le_bytes([*ico.get(o)?, *ico.get(o + 1)?]));
    let rd32 = |o: usize| Some(u32::from_le_bytes([*ico.get(o)?, *ico.get(o + 1)?, *ico.get(o + 2)?, *ico.get(o + 3)?]));
    if rd16(0)? != 0 || rd16(2)? != 1 {
        return None;
    }
    let count = rd16(4)? as usize;
    let mut out = Vec::new();
    res_entry(&mut out, 0, 0, 0, &[]); // the empty first entry every .res starts with
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(count as u16).to_le_bytes());
    for i in 0..count {
        let e = 6 + i * 16;
        let len = rd32(e + 8)? as usize;
        let off = rd32(e + 12)? as usize;
        let img = ico.get(off..off + len)?;
        let id = (i + 1) as u16;
        res_entry(&mut out, 3, id, 0x1010, img); // RT_ICON, moveable | discardable
        group.extend_from_slice(ico.get(e..e + 8)?); // width, height, colours, reserved, planes, bit count
        group.extend_from_slice(&(len as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    res_entry(&mut out, 14, 1, 0x1030, &group); // RT_GROUP_ICON, moveable | pure | discardable
    Some(out)
}
