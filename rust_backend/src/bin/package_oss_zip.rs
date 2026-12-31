//! 开源版分发包组装：从 dist/XiaoyuToolbox-OSS.exe、README.md、LICENSE、VERSION 打包为 Zip，并生成 SHA256 校验文件。
use flate2::{write::DeflateEncoder, Compression, Crc};
use std::{
    env,
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};
use xy_backend::common::sha256;

const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const VERSION_NEEDED: u16 = 20;
const FLAG_UTF8: u16 = 0x0800;
const METHOD_DEFLATE: u16 = 8;
const DOS_TIME_ZERO: u16 = 0;
const DOS_DATE_EPOCH_1980: u16 = 0x0021; // 1980-01-01

fn main() -> ExitCode {
    match run_from_args(env::args().skip(1)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("{msg}");
            }
            ExitCode::from(1)
        }
    }
}

fn run_from_args<I>(args: I) -> Result<(), String>
where
    I: IntoIterator<Item = String>,
{
    let mut specified_root: Option<String> = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        if arg == "--root" {
            let val = it
                .next()
                .ok_or_else(|| "[package] 错误：--root 缺少目录参数".to_owned())?;
            specified_root = Some(val);
        } else if let Some(val) = arg.strip_prefix("--root=") {
            specified_root = Some(val.to_owned());
        } else if arg == "-h" || arg == "--help" {
            println!("用法: package_oss_zip [--root <XiaoyuToolbox-OSS 仓库根目录>]");
            return Ok(());
        } else {
            return Err(format!("[package] 错误：未知参数 {arg}"));
        }
    }
    let oss_root = resolve_oss_root(specified_root.as_deref());
    package_root(&oss_root)
}

fn resolve_oss_root(specified: Option<&str>) -> PathBuf {
    if let Some(raw) = specified {
        let p = PathBuf::from(raw);
        if p.is_dir() {
            return fs::canonicalize(&p).unwrap_or(p);
        }
    }
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let cwd_abs = fs::canonicalize(&cwd).unwrap_or_else(|_| cwd.clone());
    for anc in cwd_abs.ancestors() {
        if anc.join("native_desktop").join("Cargo.toml").is_file() {
            return anc.to_path_buf();
        }
    }
    if let Some(parent) = Path::new(env!("CARGO_MANIFEST_DIR")).parent() {
        if parent.join("native_desktop").join("Cargo.toml").is_file() {
            return fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
        }
        let peer = parent.join("XiaoyuToolbox-OSS");
        if peer.is_dir() {
            return fs::canonicalize(&peer).unwrap_or(peer);
        }
    }
    cwd_abs
}

fn get_version(oss_root: &Path) -> String {
    let v_path = oss_root.join("VERSION");
    match fs::read_to_string(v_path) {
        Ok(s) if !s.trim().is_empty() => s.trim().to_owned(),
        _ => "unknown".to_owned(),
    }
}

fn collect_files(oss_root: &Path, exe_path: &Path) -> Vec<(PathBuf, String)> {
    vec![
        (exe_path.to_path_buf(), "XiaoyuToolbox-OSS.exe".to_owned()),
        (oss_root.join("README.md"), "README.md".to_owned()),
        (oss_root.join("LICENSE"), "LICENSE".to_owned()),
        (oss_root.join("VERSION"), "VERSION".to_owned()),
    ]
}

struct ZipEntryMeta {
    name: Vec<u8>,
    crc32: u32,
    comp_size: u32,
    uncomp_size: u32,
    local_offset: u32,
}

fn write_zip(zip_path: &Path, files: &[(PathBuf, String)]) -> Result<(), String> {
    let file = File::create(zip_path)
        .map_err(|e| format!("[package] 创建 Zip 失败 ({}): {e}", zip_path.display()))?;
    let mut w = BufWriter::new(file);
    let mut offset: u64 = 0;
    let mut central: Vec<ZipEntryMeta> = Vec::with_capacity(files.len());

    for (src, arc) in files {
        if !src.is_file() {
            return Err(format!("[package] 缺少文件: {}", src.display()));
        }
        let raw = fs::read(src)
            .map_err(|e| format!("[package] 读取文件失败 ({}): {e}", src.display()))?;
        println!("  + {arc} ({} bytes)", raw.len());
        let uncomp_size = u32::try_from(raw.len())
            .map_err(|_| format!("[package] 文件超过 4GB Zip 上限: {arc}"))?;
        let mut crc = Crc::new();
        crc.update(&raw);
        let crc32 = crc.sum();

        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&raw)
            .map_err(|e| format!("[package] 压缩失败 ({arc}): {e}"))?;
        let compressed = enc
            .finish()
            .map_err(|e| format!("[package] 压缩结束失败 ({arc}): {e}"))?;
        let comp_size = u32::try_from(compressed.len())
            .map_err(|_| format!("[package] 压缩后超过 4GB Zip 上限: {arc}"))?;

        let name = arc.as_bytes().to_vec();
        let name_len = u16::try_from(name.len())
            .map_err(|_| format!("[package] 路径过长: {arc}"))?;
        let local_offset = u32::try_from(offset)
            .map_err(|_| "[package] Zip 总大小超过 4GB 上限".to_owned())?;

        write_u32(&mut w, LOCAL_FILE_HEADER_SIG)?;
        write_u16(&mut w, VERSION_NEEDED)?;
        write_u16(&mut w, FLAG_UTF8)?;
        write_u16(&mut w, METHOD_DEFLATE)?;
        write_u16(&mut w, DOS_TIME_ZERO)?;
        write_u16(&mut w, DOS_DATE_EPOCH_1980)?;
        write_u32(&mut w, crc32)?;
        write_u32(&mut w, comp_size)?;
        write_u32(&mut w, uncomp_size)?;
        write_u16(&mut w, name_len)?;
        write_u16(&mut w, 0)?; // extra len
        w.write_all(&name).map_err(io_err)?;
        w.write_all(&compressed).map_err(io_err)?;

        offset = offset
            .checked_add(30 + name.len() as u64 + compressed.len() as u64)
            .ok_or_else(|| "[package] Zip 偏移溢出".to_owned())?;

        central.push(ZipEntryMeta {
            name,
            crc32,
            comp_size,
            uncomp_size,
            local_offset,
        });
    }

    let cd_offset = u32::try_from(offset)
        .map_err(|_| "[package] Zip 中央目录偏移超过 4GB 上限".to_owned())?;
    let mut cd_size: u64 = 0;

    for meta in &central {
        let name_len = meta.name.len() as u16;
        write_u32(&mut w, CENTRAL_DIR_HEADER_SIG)?;
        write_u16(&mut w, VERSION_NEEDED)?;
        write_u16(&mut w, VERSION_NEEDED)?;
        write_u16(&mut w, FLAG_UTF8)?;
        write_u16(&mut w, METHOD_DEFLATE)?;
        write_u16(&mut w, DOS_TIME_ZERO)?;
        write_u16(&mut w, DOS_DATE_EPOCH_1980)?;
        write_u32(&mut w, meta.crc32)?;
        write_u32(&mut w, meta.comp_size)?;
        write_u32(&mut w, meta.uncomp_size)?;
        write_u16(&mut w, name_len)?;
        write_u16(&mut w, 0)?; // extra len
        write_u16(&mut w, 0)?; // comment len
        write_u16(&mut w, 0)?; // disk start
        write_u16(&mut w, 0)?; // internal attrs
        write_u32(&mut w, 0)?; // external attrs
        write_u32(&mut w, meta.local_offset)?;
        w.write_all(&meta.name).map_err(io_err)?;
        cd_size += 46 + meta.name.len() as u64;
    }

    let entry_count = u16::try_from(central.len())
        .map_err(|_| "[package] Zip 文件数量超过 u16 上限".to_owned())?;
    let cd_size_u32 = u32::try_from(cd_size)
        .map_err(|_| "[package] Zip 中央目录超过 4GB 上限".to_owned())?;

    write_u32(&mut w, EOCD_SIG)?;
    write_u16(&mut w, 0)?; // disk number
    write_u16(&mut w, 0)?; // start disk
    write_u16(&mut w, entry_count)?;
    write_u16(&mut w, entry_count)?;
    write_u32(&mut w, cd_size_u32)?;
    write_u32(&mut w, cd_offset)?;
    write_u16(&mut w, 0)?; // comment len
    w.flush().map_err(io_err)?;
    Ok(())
}

fn write_u16<W: Write>(w: &mut W, v: u16) -> Result<(), String> {
    w.write_all(&v.to_le_bytes()).map_err(io_err)
}

fn write_u32<W: Write>(w: &mut W, v: u32) -> Result<(), String> {
    w.write_all(&v.to_le_bytes()).map_err(io_err)
}

fn io_err(e: io::Error) -> String {
    format!("[package] 写入失败: {e}")
}

fn sha256_file_hex(path: &Path) -> Result<(u64, String), String> {
    let mut f = File::open(path)
        .map_err(|e| format!("[package] 读取文件失败 ({}): {e}", path.display()))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)
        .map_err(|e| format!("[package] 读取文件失败 ({}): {e}", path.display()))?;
    let size = buf.len() as u64;
    let digest = sha256(&buf).map_err(|e| format!("[package] 计算 SHA256 失败: {e}"))?;
    let hex = digest.iter().map(|b| format!("{b:02x}")).collect::<String>();
    Ok((size, hex))
}

fn package_root(oss_root: &Path) -> Result<(), String> {
    let out_dir = oss_root.join("dist");
    let exe_path = out_dir.join("XiaoyuToolbox-OSS.exe");
    fs::create_dir_all(&out_dir)
        .map_err(|e| format!("[package] 创建输出目录失败 ({}): {e}", out_dir.display()))?;

    if !exe_path.is_file() {
        return Err(format!("[package] 错误：未找到编译产物 {}", exe_path.display()));
    }

    let ver = get_version(oss_root);
    let zip_name = format!("XiaoyuToolbox-OSS-v{ver}-win-x64.zip");
    let zip_path = out_dir.join(&zip_name);

    let files_to_pack = collect_files(oss_root, &exe_path);

    println!("[package] 目标仓库: {}", oss_root.display());
    println!("[package] 正在创建分发压缩包: {}", zip_path.display());
    write_zip(&zip_path, &files_to_pack)?;

    let (zip_size, zip_hash) = sha256_file_hex(&zip_path)?;
    let (exe_size, exe_hash) = sha256_file_hex(&exe_path)?;

    let zip_sha_path = out_dir.join(format!("{zip_name}.sha256"));
    fs::write(&zip_sha_path, format!("{zip_hash}  {zip_name}\n")).map_err(io_err)?;

    let exe_sha_path = out_dir.join("XiaoyuToolbox-OSS.exe.sha256");
    fs::write(&exe_sha_path, format!("{exe_hash}  XiaoyuToolbox-OSS.exe\n")).map_err(io_err)?;

    let checksums_path = out_dir.join("checksums.txt");
    fs::write(
        &checksums_path,
        format!("{zip_hash}  {zip_name}\n{exe_hash}  XiaoyuToolbox-OSS.exe\n"),
    )
    .map_err(io_err)?;

    let zip_mb = zip_size as f64 / (1024.0 * 1024.0);
    let exe_mb = exe_size as f64 / (1024.0 * 1024.0);
    let table_path = out_dir.join("release_assets_table.md");
    let table_content = format!(
        "### 📦 资产下载与校验\n\n\
         | 文件名 | 说明 | 大小 | SHA256 |\n\
         |---|---|---|---|\n\
         | `{zip_name}` | 绿色免安装压缩包（推荐，解压直接运行） | ~{zip_mb:.2} MB | `{zip_hash}` |\n\
         | `XiaoyuToolbox-OSS.exe` | 独立单文件程序，下载直接运行 | ~{exe_mb:.2} MB | `{exe_hash}` |\n"
    );
    fs::write(&table_path, table_content).map_err(io_err)?;

    println!("[package] 打包完成！");
    println!("  Zip 文件: {} ({zip_mb:.2} MB)", zip_path.display());
    println!("  Zip SHA256: {zip_hash}");
    println!("  Exe 文件: {} ({exe_mb:.2} MB)", exe_path.display());
    println!("  Exe SHA256: {exe_hash}");
    println!("  校验清单: {}", checksums_path.display());
    println!("  Release 说明表格: {}", table_path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::DeflateDecoder;

    fn read_u16(b: &[u8], off: usize) -> u16 {
        u16::from_le_bytes([b[off], b[off + 1]])
    }

    fn read_u32(b: &[u8], off: usize) -> u32 {
        u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
    }

    fn parse_zip_entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let eocd_pos = bytes
            .windows(4)
            .rposition(|w| w == EOCD_SIG.to_le_bytes())
            .expect("missing EOCD");
        let count = read_u16(bytes, eocd_pos + 10) as usize;
        let cd_off = read_u32(bytes, eocd_pos + 16) as usize;
        let mut cursor = cd_off;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            assert_eq!(read_u32(bytes, cursor), CENTRAL_DIR_HEADER_SIG);
            let crc_cd = read_u32(bytes, cursor + 16);
            let comp_size = read_u32(bytes, cursor + 20) as usize;
            let uncomp_size = read_u32(bytes, cursor + 24) as usize;
            let name_len = read_u16(bytes, cursor + 28) as usize;
            let extra_len = read_u16(bytes, cursor + 30) as usize;
            let comment_len = read_u16(bytes, cursor + 32) as usize;
            let local_off = read_u32(bytes, cursor + 42) as usize;
            let name = String::from_utf8(bytes[cursor + 46..cursor + 46 + name_len].to_vec()).unwrap();
            cursor += 46 + name_len + extra_len + comment_len;

            assert_eq!(read_u32(bytes, local_off), LOCAL_FILE_HEADER_SIG);
            let lf_name_len = read_u16(bytes, local_off + 26) as usize;
            let lf_extra_len = read_u16(bytes, local_off + 28) as usize;
            let data_start = local_off + 30 + lf_name_len + lf_extra_len;
            let comp = &bytes[data_start..data_start + comp_size];

            let mut dec = DeflateDecoder::new(comp);
            let mut plain = Vec::new();
            dec.read_to_end(&mut plain).unwrap();
            assert_eq!(plain.len(), uncomp_size);
            let mut crc = Crc::new();
            crc.update(&plain);
            assert_eq!(crc.sum(), crc_cd);
            out.push((name, plain));
        }
        out
    }

    #[test]
    fn packages_zip_and_checksums_roundtrip() {
        let dir = env::temp_dir().join(format!("xy-pkg-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("dist")).unwrap();
        fs::write(dir.join("VERSION"), "3.0.1\n").unwrap();
        fs::write(dir.join("README.md"), "# Demo\n").unwrap();
        fs::write(dir.join("LICENSE"), "MIT\n").unwrap();
        fs::write(dir.join("dist/XiaoyuToolbox-OSS.exe"), b"MZ-dummy-exe-payload").unwrap();

        package_root(&dir).unwrap();

        let zip_name = "XiaoyuToolbox-OSS-v3.0.1-win-x64.zip";
        let zip_path = dir.join("dist").join(zip_name);
        let zip_bytes = fs::read(&zip_path).unwrap();
        let entries = parse_zip_entries(&zip_bytes);
        assert_eq!(
            entries.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            vec![
                "XiaoyuToolbox-OSS.exe",
                "README.md",
                "LICENSE",
                "VERSION",
            ]
        );
        assert_eq!(entries[0].1, b"MZ-dummy-exe-payload");
        assert_eq!(entries[1].1, b"# Demo\n");
        assert_eq!(entries[2].1, b"MIT\n");
        assert_eq!(entries[3].1, b"3.0.1\n");

        let (_, zip_hash) = sha256_file_hex(&zip_path).unwrap();
        let (_, exe_hash) = sha256_file_hex(&dir.join("dist/XiaoyuToolbox-OSS.exe")).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("dist").join(format!("{zip_name}.sha256"))).unwrap(),
            format!("{zip_hash}  {zip_name}\n")
        );
        assert_eq!(
            fs::read_to_string(dir.join("dist/XiaoyuToolbox-OSS.exe.sha256")).unwrap(),
            format!("{exe_hash}  XiaoyuToolbox-OSS.exe\n")
        );
        assert_eq!(
            fs::read_to_string(dir.join("dist/checksums.txt")).unwrap(),
            format!("{zip_hash}  {zip_name}\n{exe_hash}  XiaoyuToolbox-OSS.exe\n")
        );
        let table = fs::read_to_string(dir.join("dist/release_assets_table.md")).unwrap();
        assert!(table.contains(zip_name));
        assert!(table.contains(&zip_hash));
        assert!(table.contains(&exe_hash));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fails_cleanly_when_exe_missing() {
        let dir = env::temp_dir().join(format!("xy-pkg-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let err = package_root(&dir).unwrap_err();
        assert!(err.contains("未找到编译产物"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }
}
