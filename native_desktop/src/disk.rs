use std::{collections::BTreeMap, fs, path::{Component, Path, PathBuf}};
use crate::services::{Listing, Row};

const LIMIT: usize = 100_000;
const MAX_DEPTH: usize = 48;

#[cfg(windows)]
mod volumes {
    #[link(name="kernel32")]
    extern "system" {
        pub fn GetLogicalDrives() -> u32;
        pub fn GetDriveTypeW(root: *const u16) -> u32;
        pub fn GetDiskFreeSpaceExW(root: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    pub fn root(letter: u8) -> [u16; 4] { [letter as u16, b':' as u16, b'\\' as u16, 0] }
    pub fn kind(root: &[u16; 4]) -> Option<&'static str> {
        // root is always a NUL-terminated drive root. Never query space on mapped or optical drives.
        match unsafe { GetDriveTypeW(root.as_ptr()) } {
            2=>Some("可移动"), 3=>Some("本地磁盘"), 6=>Some("内存盘"), _=>None
        }
    }
}
#[cfg(windows)]
pub fn drives() -> Result<Listing, &'static str> {
    // No directory reads, process launch or network service needed.
    let mask=unsafe { volumes::GetLogicalDrives() };
    if mask==0 { return Err("无法枚举本机盘符"); }
    let rows=(0..26).filter_map(|i| {
        if mask & (1<<i)==0 { return None; }
        let letter=b'A'+i;
        let root=volumes::root(letter);
        let kind=volumes::kind(&root)?;
        let (mut available,mut total)=(0u64,0u64);
        // All output pointers are writable values or NULL; the root remains live for the call.
        let known=unsafe { volumes::GetDiskFreeSpaceExW(root.as_ptr(),&mut available,&mut total,std::ptr::null_mut()) }!=0;
        let name=format!("{}:\\",letter as char);
        Some(Row {
            id:name.clone(),title:name,subtitle:kind.into(),rank:0,metrics:Vec::new(),
            free_percent:super::services::free_percent(known.then_some(available),known.then_some(total)),
            tag:if known {format!("{:.1} GiB 可用",available as f64/1073741824.0)}else{"容量不可用".into()},
            detail:if known {format!("容量：{total} 字节\n当前用户可用：{available} 字节")}else{"未能读取容量，不按零计算。".into()},
        })
    }).collect();
    Ok(Listing{rows,note:"Windows 原生磁盘信息 · 不依赖本机服务".into()})
}
fn blocked_kind(m:&fs::Metadata)->bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if m.file_attributes() & 0x400 != 0 { return true; } // every reparse point, including junctions
    }
    m.file_type().is_symlink()
}
fn normalize(p:&Path)->Result<PathBuf,&'static str>{
    if !p.is_absolute() || p.components().any(|part|matches!(part,Component::ParentDir)){
        return Err("请输入不含 .. 的本机绝对目录");
    }
    #[cfg(windows)]
    {
        let Some(Component::Prefix(prefix))=p.components().next() else {return Err("仅扫描本机盘符目录");};
        let std::path::Prefix::Disk(letter)=prefix.kind() else {return Err("不扫描 UNC 或设备路径");};
        if volumes::kind(&volumes::root(letter)).is_none() { return Err("不扫描映射网络盘、光驱或未知盘符"); }
    }
    for ancestor in p.ancestors() {
        if ancestor.as_os_str().is_empty(){continue;}
        let info=fs::symlink_metadata(ancestor).map_err(|_|"无法读取目录路径")?;
        if blocked_kind(&info){return Err("不扫描符号链接或重解析目录");}
    }
    if !fs::metadata(p).map_err(|_|"目录不可访问")?.is_dir(){return Err("请选择目录，不是文件");}
    Ok(p.to_path_buf())
}

pub fn scan(input:&str)->Result<Listing,&'static str> {
    visit(Path::new(input.trim()), LIMIT, MAX_DEPTH)
}
fn visit(path:&Path,limit:usize,max_depth:usize)->Result<Listing,&'static str> {
    let root=normalize(path)?;
    let root_entries=fs::read_dir(&root).map_err(|_|"无法列出目录")?;
    let mut by_group=BTreeMap::<String,(u64,u64)>::new();
    let mut stack=vec![(root_entries, String::new(), 0)];
    let (mut seen,mut files,mut bytes,mut skipped)=(0,0u64,0u64,0usize);
    let mut truncated=false;
    while let Some((mut it,group,depth))=stack.pop(){
        let entry=match it.next(){Some(e)=>e,None=>continue};
        if seen>=limit{truncated=true;break}
        seen+=1;
        stack.push((it,group.clone(),depth));
        let Ok(entry)=entry else {skipped+=1;continue};
        let path=entry.path();
        let Ok(info)=fs::symlink_metadata(&path) else {skipped+=1;continue};
        if blocked_kind(&info){skipped+=1;continue;}
        let key=if group.is_empty(){entry.file_name().to_string_lossy().into_owned()}else{group};
        if info.is_dir() {
            if depth>=max_depth {truncated=true;continue}
            // Recheck immediately before opening to avoid following normal reparse directories.
            match fs::symlink_metadata(&path) {
                Ok(m) if m.is_dir() && !blocked_kind(&m) => match fs::read_dir(&path) {
                    Ok(children)=>stack.push((children,key,depth+1)),Err(_)=>skipped+=1,
                },
                _=>skipped+=1,
            }
        }else if info.is_file(){
            let pair=by_group.entry(key).or_default();
            pair.0=pair.0.saturating_add(info.len());pair.1=pair.1.saturating_add(1);
            bytes=bytes.saturating_add(info.len());files=files.saturating_add(1);
        }
    }
    let mut groups:Vec<_>=by_group.into_iter().collect();
    groups.sort_by_key(|x|std::cmp::Reverse(x.1.0));
    let rows=groups.into_iter().take(150).enumerate().map(|(i,(name,(size,count)))|Row{
        id:format!("disk-{i}"),title:name,rank:0,metrics:Vec::new(),free_percent:None,subtitle:format!("{count} 个文件"),tag:format!("{:.2} MiB",size as f64/1048576.0),
        detail:format!("{size} 字节 · {count} 个文件（逻辑大小）")
    }).collect();
    let suffix=if truncated{" · 达到扫描上限，结果不完整"}else{""};
    Ok(Listing{rows,note:format!("{files} 个文件 · {bytes} 字节 · 跳过 {skipped} 项{suffix}")})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn scan_counts_nested_and_zero_size_without_touching_files(){
        let path=std::env::temp_dir().join(format!("xy-native-scan-{}",std::process::id()));
        fs::create_dir(&path).unwrap();
        let sub=path.join("example"); fs::create_dir(&sub).unwrap();
        let a=sub.join("one.txt");let b=path.join("zero");
        fs::write(&a,b"abc").unwrap();fs::write(&b,b"").unwrap();
        let got=visit(&path,100,5).unwrap();
        assert_eq!(got.rows[0].title,"example");
        assert!(got.note.contains("2 个文件 · 3 字节"));
        assert!(visit(&path,1,5).unwrap().note.contains("结果不完整"));
        assert_eq!(fs::read(&a).unwrap(),b"abc");
        fs::remove_file(a).unwrap();fs::remove_file(b).unwrap();
        fs::remove_dir(sub).unwrap();fs::remove_dir(path).unwrap();
    }
    #[test] fn refuses_relative_parent_and_network_roots(){
        assert!(scan("relative/path").is_err());
        #[cfg(windows)] { assert!(scan(r"C:\item\..").is_err()); assert!(scan(r"\\server\share\path").is_err()); }
        #[cfg(not(windows))] assert!(scan("/tmp/item/..").is_err());
    }
}
