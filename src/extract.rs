use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes::Aes256;
use aes::cipher::{BlockDecrypt, KeyInit, generic_array::GenericArray};
use base64::Engine as _;
use serde::Serialize;
use sha1::{Digest, Sha1};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

const VS_FIXED_FILE_INFO: [u8; 4] = [0xBD, 0x04, 0xEF, 0xFE];
const PAK_MAGIC: [u8; 4] = 0x5A6F_12E1u32.to_le_bytes();
const USMAP_MAGIC: u16 = 0x30C4;

#[cfg(all(target_os = "windows", embed_usmapgen))]
const EMBEDDED_USMAPGEN: &[u8] = include_bytes!("../tools/usmapgen.exe");

#[derive(Debug, Clone)]
pub struct GameInfo {
    pub is_valid: bool,
    pub game_dir: PathBuf,
    pub exe_path: Option<PathBuf>,
    pub exe_size: u64,
    pub engine_version: Option<String>,
    pub pak_count: usize,
    pub utoc_count: usize,
    pub archive_bytes: u64,
    pub error: Option<String>,
}

impl GameInfo {
    pub fn containers(&self) -> String {
        match (self.utoc_count > 0, self.pak_count > 0) {
            (true, true) => format!("IoStore ({} .utoc) + Pak ({} .pak)", self.utoc_count, self.pak_count),
            (true, false) => format!("IoStore ({} .utoc)", self.utoc_count),
            (false, true) => format!("Pak ({} .pak)", self.pak_count),
            (false, false) => "No archives found".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AesKey {
    pub hex: String,
    pub base64: String,
    pub method: String,
    pub pak_name: String,
    pub pak_version: u32,
    pub key_guid: String,
}

#[derive(Debug, Clone)]
pub struct UsmapFile {
    pub path: PathBuf,
    pub size: u64,
    pub version: u8,
    pub compression: String,
}

#[derive(Debug, Clone)]
pub struct OutputSummary {
    pub output_dir: PathBuf,
    pub game: GameInfo,
    pub aes: Option<AesKey>,
    pub usmap: UsmapFile,
}

struct PakFooter {
    path: PathBuf,
    version: u32,
    index_offset: u64,
    index_size: u64,
    index_sha1: [u8; 20],
    key_guid: String,
    encrypted: bool,
}

fn canonical_clean(path: &Path) -> PathBuf {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(target_os = "windows")]
    if let Some(s) = canon.to_str() {
        if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(local) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(local);
        }
    }
    canon
}

pub fn find_default_game_dir() -> String {
    let mut roots = Vec::new();
    #[cfg(target_os = "windows")]
    {
        roots.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
        roots.push(PathBuf::from(r"C:\Program Files\Steam"));
    }
    #[cfg(not(target_os = "windows"))]
    if let Ok(home) = std::env::var("HOME") {
        let h = PathBuf::from(home);
        roots.push(h.join(".local/share/Steam"));
        roots.push(h.join(".steam/steam"));
        roots.push(h.join(".var/app/com.valvesoftware.Steam/data/Steam"));
    }

    let mut libs = HashSet::new();
    for root in roots.into_iter().filter(|r| r.is_dir()) {
        if let Ok(vdf) = fs::read_to_string(root.join("steamapps").join("libraryfolders.vdf")) {
            for line in vdf.lines() {
                if let Some(rest) = line.trim().strip_prefix("\"path\"") {
                    if let Some(p) = rest.trim().strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                        let path = PathBuf::from(p.replace("\\\\", "\\"));
                        if path.is_dir() {
                            libs.insert(path);
                        }
                    }
                }
            }
        }
        libs.insert(root);
    }

    libs.into_iter()
        .map(|l| l.join("steamapps").join("common").join("The Isle"))
        .find(|p| p.is_dir())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn inspect_game(dir_str: &str) -> GameInfo {
    let path = PathBuf::from(dir_str.trim());
    if dir_str.trim().is_empty() || !path.is_dir() {
        return GameInfo {
            is_valid: false,
            game_dir: path,
            exe_path: None,
            exe_size: 0,
            engine_version: None,
            pak_count: 0,
            utoc_count: 0,
            archive_bytes: 0,
            error: Some("Game folder does not exist.".into()),
        };
    }

    let game_dir = canonical_clean(&path);
    let exe_path = find_shipping_exe(&game_dir);
    let paks_dir = find_paks_dir(&game_dir);
    let exe_size = exe_path.as_ref().and_then(|p| fs::metadata(p).ok()).map_or(0, |m| m.len());

    let (mut pak_count, mut utoc_count, mut archive_bytes) = (0, 0, 0u64);
    if let Some(ref paks) = paks_dir {
        walk_files(paks, 4, &mut |f| {
            let ext = f.extension().and_then(|e| e.to_str()).unwrap_or("");
            let len = fs::metadata(f).map_or(0, |m| m.len());
            if ext.eq_ignore_ascii_case("pak") {
                pak_count += 1;
                archive_bytes += len;
            } else if ext.eq_ignore_ascii_case("utoc") {
                utoc_count += 1;
                archive_bytes += len;
            } else if ext.eq_ignore_ascii_case("ucas") {
                archive_bytes += len;
            }
        });
    }

    let engine_version = exe_path.as_deref().and_then(detect_engine_version);
    let is_valid = exe_path.is_some() && paks_dir.is_some() && (pak_count > 0 || utoc_count > 0);
    let error = if is_valid {
        None
    } else if exe_path.is_none() {
        Some("No Shipping executable found in this folder.".into())
    } else {
        Some("No Content/Paks archives (.pak / .utoc) found in this folder.".into())
    };

    GameInfo {
        is_valid,
        game_dir,
        exe_path,
        exe_size,
        engine_version,
        pak_count,
        utoc_count,
        archive_bytes,
        error,
    }
}

pub async fn run_generation(
    game_dir: String,
    output_dir: String,
    cancel: Arc<AtomicBool>,
) -> Result<OutputSummary, String> {
    let dir_clone = game_dir.clone();
    let game = tokio::task::spawn_blocking(move || inspect_game(&dir_clone))
        .await
        .map_err(|e| format!("Task failed: {e}"))?;

    if !game.is_valid {
        return Err(game.error.unwrap_or_else(|| "Invalid game folder.".into()));
    }
    let exe_path = game.exe_path.clone().ok_or("Executable not found.")?;

    let out_raw = PathBuf::from(output_dir.trim());
    fs::create_dir_all(&out_raw).map_err(|e| format!("Failed to create output folder: {e}"))?;
    let out_dir = canonical_clean(&out_raw);

    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelled".into());
    }

    let gdir = game.game_dir.clone();
    let c_aes = cancel.clone();
    let aes = tokio::task::spawn_blocking(move || extract_aes_key(&gdir, &c_aes))
        .await
        .map_err(|e| format!("Task failed: {e}"))??;

    if let Some(ref key) = aes {
        tokio::fs::write(out_dir.join("aes_key.txt"), format!("{}\n", key.hex))
            .await
            .map_err(|e| format!("Failed to write aes_key.txt: {e}"))?;
    }

    let ver = game
        .engine_version
        .as_deref()
        .map(|v| v.replace(' ', "").replace('/', "_"))
        .unwrap_or_else(|| "UE".into());
    let stem = exe_path.file_stem().and_then(|s| s.to_str()).unwrap_or("Game");
    let prefix = if stem.to_ascii_lowercase().starts_with("theisle") {
        "TheIsle".to_string()
    } else {
        stem.replace("-Win64-Shipping", "")
    };
    let usmap_name = format!("{prefix}_{ver}.usmap");
    let usmap = generate_usmap(&exe_path, &out_dir.join(&usmap_name), &cancel).await?;

    write_metadata(&out_dir, &game, &exe_path, aes.as_ref(), &usmap, &usmap_name).await?;

    Ok(OutputSummary {
        output_dir: out_dir,
        game,
        aes,
        usmap,
    })
}

fn extract_aes_key(game_dir: &Path, cancel: &AtomicBool) -> Result<Option<AesKey>, String> {
    let paks_dir = find_paks_dir(game_dir)
        .ok_or_else(|| format!("Could not locate Paks directory under '{}'.", game_dir.display()))?;

    let mut paks = Vec::new();
    walk_files(&paks_dir, 4, &mut |p| {
        if p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pak")) {
            paks.push((fs::metadata(p).map_or(0, |m| m.len()), p.to_path_buf()));
        }
    });
    paks.sort_by(|a, b| b.0.cmp(&a.0));

    let Some(pak) = paks.into_iter().filter_map(|(_, p)| read_pak_footer(&p)).find(|f| f.encrypted) else {
        return Ok(None);
    };

    let exe_path = find_shipping_exe(game_dir).ok_or("Encrypted pak found, but no Shipping executable found.")?;
    let mut block0 = [0u8; 32];
    {
        let mut f = File::open(&pak.path).map_err(|e| format!("Failed to open pak: {e}"))?;
        f.seek(SeekFrom::Start(pak.index_offset)).map_err(|e| e.to_string())?;
        f.read_exact(&mut block0).map_err(|e| e.to_string())?;
    }

    let exe = fs::read(&exe_path).map_err(|e| format!("Failed to read executable: {e}"))?;
    let (start, len) = pe_section_range(&exe, b".text").unwrap_or((0, exe.len()));
    let text = &exe[start..start + len];

    let found = scan_imm32_dwords(text, start, &pak, &block0, cancel)?
        .or(scan_string_keys(&exe, &pak, &block0, cancel)?);

    let Some((raw, method)) = found else {
        return Err(format!("Failed to extract a verified AES-256 key from '{}'.", exe_path.display()));
    };

    Ok(Some(AesKey {
        hex: format!("0x{}", hex::encode_upper(raw)),
        base64: base64::engine::general_purpose::STANDARD.encode(raw),
        method,
        pak_name: pak.path.file_name().and_then(|n| n.to_str()).unwrap_or_default().into(),
        pak_version: pak.version,
        key_guid: pak.key_guid,
    }))
}

fn scan_imm32_dwords(
    text: &[u8],
    base_offset: usize,
    pak: &PakFooter,
    block0: &[u8; 32],
    cancel: &AtomicBool,
) -> Result<Option<([u8; 32], String)>, String> {
    let mut cand = [0u8; 32];

    // Match 8x mov [base + disp8], imm32 for [rbp+d8], [rsp+d8], and [reg+d8]
    for mode in 0..3u8 {
        let step = if mode == 1 { 8 } else { 7 };
        let end = text.len().saturating_sub(step);
        for i in 0..end {
            if (i & 0xF_FFFF) == 0 && cancel.load(Ordering::Relaxed) {
                return Err("Cancelled".into());
            }

            let (base_disp, reg_modrm, imm_off): (i32, u8, usize) = match mode {
                0 if text[i] == 0xC7 && text[i + 1] == 0x45 => (text[i + 2] as i8 as i32, 0x45, 3),
                1 if text[i] == 0xC7 && text[i + 1] == 0x44 && text[i + 2] == 0x24 => (text[i + 3] as i32, 0x44, 4),
                2 if text[i] == 0xC7 && text[i + 1] <= 7 && text[i + 1] != 4 && text[i + 1] != 5 => {
                    (0, 0x40 | text[i + 1], 2)
                }
                _ => continue,
            };

            let mut mask = 1u8;
            cand[0..4].copy_from_slice(&text[i + imm_off..i + imm_off + 4]);
            let win_end = (i + 140).min(end);
            let mut j = i + imm_off + 4;

            while j < win_end {
                let matched = match mode {
                    0 if text[j] == 0xC7 && text[j + 1] == 0x45 => Some((text[j + 2] as i8 as i32 - base_disp, 3, 7)),
                    1 if text[j] == 0xC7 && text[j + 1] == 0x44 && text[j + 2] == 0x24 => {
                        Some((text[j + 3] as i32 - base_disp, 4, 8))
                    }
                    2 if text[j] == 0xC7 && text[j + 1] == reg_modrm => Some((text[j + 2] as i32, 3, 7)),
                    _ => None,
                };
                if let Some((diff, ioff, adv)) = matched {
                    if (4..=28).contains(&diff) && (diff & 3) == 0 {
                        let slot = (diff >> 2) as u8;
                        if (mask & (1 << slot)) == 0 {
                            mask |= 1 << slot;
                            let o = diff as usize;
                            cand[o..o + 4].copy_from_slice(&text[j + ioff..j + ioff + 4]);
                            if mask == 0xFF {
                                break;
                            }
                        }
                        j += adv;
                        continue;
                    }
                }
                j += 1;
            }

            if mask == 0xFF && fast_check_key(&cand, block0) && verify_key_full(pak, &cand) {
                let file_off = base_offset + i;
                let tag = match mode {
                    0 => format!(".text mov [rbp{base_disp:+#X}] @ 0x{file_off:X}"),
                    1 => format!(".text mov [rsp+0x{base_disp:X}] @ 0x{file_off:X}"),
                    _ => format!(".text mov [reg] @ 0x{file_off:X}"),
                };
                return Ok(Some((cand, tag)));
            }
        }
    }
    Ok(None)
}

fn scan_string_keys(
    exe: &[u8],
    pak: &PakFooter,
    block0: &[u8; 32],
    cancel: &AtomicBool,
) -> Result<Option<([u8; 32], String)>, String> {
    let is_b64 = |b: u8| b.is_ascii_alphanumeric() || b == b'+' || b == b'/';
    let mut i = 0;
    while i + 44 <= exe.len() {
        if (i & 0xF_FFFF) == 0 && cancel.load(Ordering::Relaxed) {
            return Err("Cancelled".into());
        }
        if exe[i + 43] == b'=' && exe[i..i + 43].iter().all(|&b| is_b64(b)) {
            if let Ok(d) = base64::engine::general_purpose::STANDARD.decode(&exe[i..i + 44]) {
                if let Ok(k) = <[u8; 32]>::try_from(d.as_slice()) {
                    if fast_check_key(&k, block0) && verify_key_full(pak, &k) {
                        return Ok(Some((k, "Base64 string".into())));
                    }
                }
            }
            i += 44;
            continue;
        }
        if i + 64 <= exe.len() && exe[i..i + 64].iter().all(u8::is_ascii_hexdigit) {
            if let Ok(d) = hex::decode(&exe[i..i + 64]) {
                if let Ok(k) = <[u8; 32]>::try_from(d.as_slice()) {
                    if fast_check_key(&k, block0) && verify_key_full(pak, &k) {
                        return Ok(Some((k, "Hex string".into())));
                    }
                }
            }
            i += 64;
            continue;
        }
        i += 1;
    }
    Ok(None)
}

fn fast_check_key(key: &[u8; 32], block0: &[u8; 32]) -> bool {
    let cipher = Aes256::new(GenericArray::from_slice(key));
    let mut dec = *block0;
    cipher.decrypt_block(GenericArray::from_mut_slice(&mut dec[0..16]));
    cipher.decrypt_block(GenericArray::from_mut_slice(&mut dec[16..32]));

    let slen = i32::from_le_bytes([dec[0], dec[1], dec[2], dec[3]]);
    if !(2..=64).contains(&slen) {
        return false;
    }
    let check_len = (slen as usize).min(dec.len() - 4);
    let mut has_path_char = false;
    for i in 0..check_len {
        let b = dec[4 + i];
        if i == slen as usize - 1 {
            if b != 0 {
                return false;
            }
        } else {
            if !(32..127).contains(&b) {
                return false;
            }
            if b == b'/' || b == b'.' {
                has_path_char = true;
            }
        }
    }
    has_path_char
}

fn verify_key_full(pak: &PakFooter, key: &[u8; 32]) -> bool {
    if pak.index_size == 0 || (pak.index_size & 15) != 0 {
        return false;
    }
    let mut buf = vec![0u8; pak.index_size as usize];
    let Ok(mut f) = File::open(&pak.path) else { return false };
    if f.seek(SeekFrom::Start(pak.index_offset)).is_err() || f.read_exact(&mut buf).is_err() {
        return false;
    }
    let cipher = Aes256::new(GenericArray::from_slice(key));
    for chunk in buf.chunks_exact_mut(16) {
        cipher.decrypt_block(GenericArray::from_mut_slice(chunk));
    }
    Sha1::digest(&buf).as_slice() == pak.index_sha1.as_slice()
}

fn read_pak_footer(path: &Path) -> Option<PakFooter> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len < 64 {
        return None;
    }
    let tail_len = len.min(512) as usize;
    let mut tail = vec![0u8; tail_len];
    f.seek(SeekFrom::Start(len - tail_len as u64)).ok()?;
    f.read_exact(&mut tail).ok()?;

    let idx = tail.windows(4).rposition(|w| w == PAK_MAGIC)?;
    if idx + 44 > tail_len {
        return None;
    }
    let version = u32::from_le_bytes(tail[idx + 4..idx + 8].try_into().ok()?);
    let index_offset = u64::from_le_bytes(tail[idx + 8..idx + 16].try_into().ok()?);
    let index_size = u64::from_le_bytes(tail[idx + 16..idx + 24].try_into().ok()?);
    let mut sha1 = [0u8; 20];
    sha1.copy_from_slice(&tail[idx + 24..idx + 44]);

    let (guid, encrypted) = if version >= 7 && idx >= 17 {
        let g = &tail[idx - 17..idx - 1];
        let d1 = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
        let d2 = u16::from_le_bytes([g[4], g[5]]);
        let d3 = u16::from_le_bytes([g[6], g[7]]);
        (
            format!("{d1:08x}-{d2:04x}-{d3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]),
            tail[idx - 1] != 0,
        )
    } else if version >= 4 && idx >= 1 {
        ("00000000-0000-0000-0000-000000000000".into(), tail[idx - 1] != 0)
    } else {
        ("00000000-0000-0000-0000-000000000000".into(), false)
    };

    Some(PakFooter {
        path: path.to_path_buf(),
        version,
        index_offset,
        index_size,
        index_sha1: sha1,
        key_guid: guid,
        encrypted,
    })
}

async fn generate_usmap(exe: &Path, output: &Path, cancel: &AtomicBool) -> Result<UsmapFile, String> {
    let bin = find_usmapgen()?;
    let out_dir = output.parent().ok_or("Invalid output path")?;
    let nonce = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let temp = out_dir.join(format!(".tmp_{nonce}.usmap"));

    let mut cmd = Command::new(&bin);
    cmd.args([exe.as_os_str(), temp.as_os_str()])
        .args(["--compression", "zstd"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    #[cfg(target_os = "windows")]
    cmd.creation_flags(0x0800_0000);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start usmapgen: {e}"))?;

    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill().await;
            let _ = fs::remove_file(&temp);
            return Err("Cancelled".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut err_str = String::new();
                if let Some(mut s) = child.stderr.take() {
                    let _ = s.read_to_string(&mut err_str).await;
                }
                if !status.success() || !temp.is_file() {
                    let _ = fs::remove_file(&temp);
                    let detail = err_str.trim();
                    return Err(format!("usmapgen failed: {}", if detail.is_empty() { format!("{status}") } else { detail.into() }));
                }
                break;
            }
            Ok(None) => tokio::time::sleep(Duration::from_millis(50)).await,
            Err(e) => {
                let _ = fs::remove_file(&temp);
                return Err(format!("usmapgen error: {e}"));
            }
        }
    }

    let (version, compression) = verify_usmap_header(&temp).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })?;

    if output.exists() {
        let _ = fs::remove_file(output);
    }
    fs::rename(&temp, output).map_err(|e| format!("Failed to save .usmap: {e}"))?;

    Ok(UsmapFile {
        path: output.to_path_buf(),
        size: fs::metadata(output).map_or(0, |m| m.len()),
        version,
        compression,
    })
}

fn find_usmapgen() -> Result<PathBuf, String> {
    let name = if cfg!(target_os = "windows") { "usmapgen.exe" } else { "usmapgen" };

    if let Ok(appdir) = std::env::var("APPDIR") {
        let bundled = PathBuf::from(appdir).join("usr/bin").join(name);
        if bundled.is_file() {
            return Ok(bundled);
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(name);
            if sibling.is_file() {
                return Ok(sibling);
            }
        }
    }

    let starts: Vec<PathBuf> = [
        std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)),
        std::env::current_dir().ok(),
    ]
    .into_iter()
    .flatten()
    .collect();

    for start in starts {
        let mut dir = Some(start.as_path());
        for _ in 0..6 {
            let Some(cur) = dir else { break };
            let cand = cur.join("tools").join(name);
            if cand.is_file() {
                return Ok(cand);
            }
            dir = cur.parent();
        }
    }

    #[cfg(all(target_os = "windows", embed_usmapgen))]
    {
        return extract_embedded_usmapgen();
    }

    #[allow(unreachable_code)]
    Err(format!("Could not find '{name}' in AppImage or tools/."))
}

#[cfg(all(target_os = "windows", embed_usmapgen))]
fn extract_embedded_usmapgen() -> Result<PathBuf, String> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let cache_dir = base.join("IsleKey");
    fs::create_dir_all(&cache_dir).map_err(|e| format!("Failed to create cache dir: {e}"))?;

    let target = cache_dir.join("usmapgen.exe");
    let up_to_date = fs::metadata(&target)
        .map(|m| m.len() == EMBEDDED_USMAPGEN.len() as u64)
        .unwrap_or(false);

    if !up_to_date {
        let tmp = cache_dir.join(format!(".usmapgen_{}.tmp", std::process::id()));
        fs::write(&tmp, EMBEDDED_USMAPGEN)
            .map_err(|e| format!("Failed to extract bundled usmapgen.exe: {e}"))?;
        if target.exists() {
            let _ = fs::remove_file(&target);
        }
        fs::rename(&tmp, &target)
            .map_err(|e| format!("Failed to place bundled usmapgen.exe: {e}"))?;
    }

    Ok(target)
}

fn verify_usmap_header(path: &Path) -> Result<(u8, String), String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let len = f.metadata().map_or(0, |m| m.len());
    if len < 16 {
        return Err("Generated .usmap file is unexpectedly small.".into());
    }
    let read_u8 = |f: &mut File| -> Result<u8, String> {
        let mut b = [0];
        f.read_exact(&mut b).map_err(|e| e.to_string())?;
        Ok(b[0])
    };
    let read_i32 = |f: &mut File| -> Result<i32, String> {
        let mut b = [0; 4];
        f.read_exact(&mut b).map_err(|e| e.to_string())?;
        Ok(i32::from_le_bytes(b))
    };

    let mut magic_b = [0; 2];
    f.read_exact(&mut magic_b).map_err(|e| e.to_string())?;
    if u16::from_le_bytes(magic_b) != USMAP_MAGIC {
        return Err("Invalid .usmap header magic.".into());
    }
    let version = read_u8(&mut f)?;

    if version >= 1 && read_i32(&mut f)? != 0 {
        if version >= 5 {
            f.seek(SeekFrom::Current(10)).map_err(|e| e.to_string())?;
            let blen = read_i32(&mut f)?;
            if (1..1024).contains(&blen) {
                f.seek(SeekFrom::Current(blen as i64)).map_err(|e| e.to_string())?;
            } else if blen < 0 && -blen < 1024 {
                f.seek(SeekFrom::Current((-blen as i64) * 2)).map_err(|e| e.to_string())?;
            }
        }
        let _ = (read_i32(&mut f)?, read_i32(&mut f)?);
        let custom = read_i32(&mut f)?;
        let pos = f.stream_position().unwrap_or(0);
        if (0..10_000).contains(&custom) && pos + (custom as u64) * 20 + 13 <= len {
            f.seek(SeekFrom::Current((custom as i64) * 20)).map_err(|e| e.to_string())?;
            let _ = read_i32(&mut f)?;
        } else {
            return Ok((version, "Zstd".into()));
        }
    }

    let comp = if f.stream_position().unwrap_or(len) < len {
        match read_u8(&mut f)? {
            0 => "None",
            1 => "Oodle",
            2 => "Brotli",
            _ => "Zstd",
        }
    } else {
        "Zstd"
    };
    Ok((version, comp.into()))
}

async fn write_metadata(
    out_dir: &Path,
    game: &GameInfo,
    exe: &Path,
    aes: Option<&AesKey>,
    usmap: &UsmapFile,
    usmap_name: &str,
) -> Result<(), String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Meta<'a> {
        generated_at_utc: String,
        game_dir: String,
        executable: String,
        engine_version: Option<&'a str>,
        has_io_store: bool,
        containers: String,
        aes_key: Option<AesMeta<'a>>,
        usmap: UsmapMeta<'a>,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct AesMeta<'a> {
        hex: &'a str,
        base64: &'a str,
        sha1_verified: bool,
        encryption_key_guid: &'a str,
        pak_archive: &'a str,
        pak_version: u32,
        extraction_method: &'a str,
        file: &'a str,
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct UsmapMeta<'a> {
        file: &'a str,
        path: String,
        size_bytes: u64,
        size_human: String,
        format_version: u8,
        compression: &'a str,
    }

    let meta = Meta {
        generated_at_utc: utc_now_iso(),
        game_dir: game.game_dir.to_string_lossy().into_owned(),
        executable: exe.to_string_lossy().into_owned(),
        engine_version: game.engine_version.as_deref(),
        has_io_store: game.utoc_count > 0,
        containers: game.containers(),
        aes_key: aes.map(|k| AesMeta {
            hex: &k.hex,
            base64: &k.base64,
            sha1_verified: true,
            encryption_key_guid: &k.key_guid,
            pak_archive: &k.pak_name,
            pak_version: k.pak_version,
            extraction_method: &k.method,
            file: "aes_key.txt",
        }),
        usmap: UsmapMeta {
            file: usmap_name,
            path: usmap.path.to_string_lossy().into_owned(),
            size_bytes: usmap.size,
            size_human: format_bytes(usmap.size),
            format_version: usmap.version,
            compression: &usmap.compression,
        },
    };

    let json = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
    tokio::fs::write(out_dir.join("keys_and_mappings.json"), json)
        .await
        .map_err(|e| format!("Failed to write keys_and_mappings.json: {e}"))
}

fn find_shipping_exe(game_dir: &Path) -> Option<PathBuf> {
    let preferred = game_dir
        .join("TheIsle")
        .join("Binaries")
        .join("Win64")
        .join("TheIsleClient-Win64-Shipping.exe");
    if preferred.is_file() {
        return Some(preferred);
    }
    let (mut shipping, mut exes) = (Vec::new(), Vec::new());
    walk_files(game_dir, 5, &mut |p| {
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            let low = name.to_ascii_lowercase();
            if low.ends_with(".exe") {
                let len = fs::metadata(p).map_or(0, |m| m.len());
                if low.ends_with("-shipping.exe") {
                    shipping.push((len, p.to_path_buf()));
                } else {
                    exes.push((len, p.to_path_buf()));
                }
            }
        }
    });
    shipping.sort_by(|a, b| b.0.cmp(&a.0));
    exes.sort_by(|a, b| b.0.cmp(&a.0));
    shipping.into_iter().chain(exes).next().map(|(_, p)| p)
}

fn find_paks_dir(game_dir: &Path) -> Option<PathBuf> {
    let preferred = game_dir.join("TheIsle").join("Content").join("Paks");
    if preferred.is_dir() {
        return Some(preferred);
    }
    if fs::read_dir(game_dir).ok()?.flatten().any(|e| {
        e.path().extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("pak") || x.eq_ignore_ascii_case("utoc"))
    }) {
        return Some(game_dir.to_path_buf());
    }
    find_dir_named(game_dir, "Paks", 4)
}

fn detect_engine_version(exe: &Path) -> Option<String> {
    if let Ok(mut f) = File::open(exe) {
        let flen = f.metadata().ok()?.len();
        let mut hdr = vec![0u8; flen.min(4096) as usize];
        if f.read_exact(&mut hdr).is_ok() {
            if let Some((ptr, size)) = pe_section_header(&hdr, b".rsrc") {
                if size <= 32 * 1024 * 1024 && (ptr as u64) + (size as u64) <= flen {
                    let mut rsrc = vec![0u8; size];
                    if f.seek(SeekFrom::Start(ptr as u64)).is_ok() && f.read_exact(&mut rsrc).is_ok() {
                        if let Some(v) = parse_vs_version(&rsrc) {
                            return Some(v);
                        }
                    }
                }
            }
        }
    }

    let data = fs::read(exe).ok()?;
    if let Some(v) = parse_vs_version(&data) {
        return Some(v);
    }
    for prefix in ["++UE5+Release-", "++UE4+Release-"] {
        let pat: Vec<u8> = prefix.encode_utf16().flat_map(u16::to_le_bytes).collect();
        if let Some(pos) = data.windows(pat.len()).position(|w| w == pat) {
            let ver: String = data[pos + pat.len()..]
                .chunks_exact(2)
                .take(16)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .map_while(|u| char::from_u32(u as u32).filter(|c| c.is_ascii_digit() || *c == '.'))
                .collect();
            if !ver.is_empty() {
                return Some(format!("UE {ver}"));
            }
        }
    }
    None
}

fn parse_vs_version(data: &[u8]) -> Option<String> {
    let mut off = 0;
    while off + 52 <= data.len() {
        let rel = data[off..].windows(4).position(|w| w == VS_FIXED_FILE_INFO)?;
        let pos = off + rel;
        if pos + 16 <= data.len() && u32::from_le_bytes(data[pos + 4..pos + 8].try_into().ok()?) == 0x0001_0000 {
            let ms = u32::from_le_bytes(data[pos + 8..pos + 12].try_into().ok()?);
            let ls = u32::from_le_bytes(data[pos + 12..pos + 16].try_into().ok()?);
            let (maj, min, bld) = (ms >> 16, ms & 0xFFFF, ls >> 16);
            if (maj == 4 || maj == 5) && min <= 30 {
                return Some(format!("UE {maj}.{min}.{bld}"));
            }
        }
        off = pos + 4;
    }
    None
}

fn pe_section_header(hdr: &[u8], target: &[u8]) -> Option<(usize, usize)> {
    if hdr.len() < 0x100 || &hdr[..2] != b"MZ" {
        return None;
    }
    let pe_off = u32::from_le_bytes(hdr[0x3C..0x40].try_into().ok()?) as usize;
    if pe_off + 24 >= hdr.len() {
        return None;
    }
    let count = u16::from_le_bytes(hdr[pe_off + 6..pe_off + 8].try_into().ok()?) as usize;
    let opt = u16::from_le_bytes(hdr[pe_off + 20..pe_off + 22].try_into().ok()?) as usize;
    let sec_off = pe_off + 24 + opt;

    for s in 0..count {
        let o = sec_off + s * 40;
        if o + 40 > hdr.len() {
            break;
        }
        let name = hdr[o..o + 8].split(|&b| b == 0).next().unwrap_or(b"");
        if name == target {
            let size = u32::from_le_bytes(hdr[o + 16..o + 20].try_into().ok()?) as usize;
            let ptr = u32::from_le_bytes(hdr[o + 20..o + 24].try_into().ok()?) as usize;
            if size > 0 {
                return Some((ptr, size));
            }
        }
    }
    None
}

fn pe_section_range(pe: &[u8], target: &[u8]) -> Option<(usize, usize)> {
    let (ptr, size) = pe_section_header(pe, target)?;
    (ptr + size <= pe.len()).then_some((ptr, size))
}

fn walk_files(dir: &Path, depth: usize, cb: &mut impl FnMut(&Path)) {
    if depth == 0 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk_files(&p, depth - 1, cb);
        } else if p.is_file() {
            cb(&p);
        }
    }
}

fn find_dir_named(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    for e in fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(name)) {
                return Some(p);
            }
            if let Some(found) = find_dir_named(&p, name, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let (mut val, mut unit) = (bytes as f64, 0);
    while val >= 1024.0 && unit < UNITS.len() - 1 {
        val /= 1024.0;
        unit += 1;
    }
    format!("{val:.1} {}", UNITS[unit])
}

fn utc_now_iso() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rem) = ((secs / 86_400) as i64, secs % 86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = (yoe as i64) + era * 400 + i64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}
