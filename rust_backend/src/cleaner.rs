//! Local scan and recycle jobs. The HTTP client never supplies a deletion target
//! directly: it selects entries in an immutable scan and must preview the same set.
use crate::py;
use regex::Regex;
use serde_json::{json,Value};
use std::{collections::{BTreeMap,BTreeSet},fs,io,path::{Path,PathBuf,Component,Prefix},
    os::windows::fs::MetadataExt,sync::{Arc,Mutex,MutexGuard,LazyLock},time::{Duration,Instant,SystemTime}};

type Reply=(u16,Value);
fn fail(code:u16,why:&str)->Reply{(code,json!({"ok":false,"error":why}))}
fn ok(v:Value)->Reply{(200,v)}
fn size(bytes:u64)->String {
    if bytes<1024{return format!("{bytes}B");}
    let mut v=bytes as f64;
    for unit in ["KB","MB","GB","TB","PB"]{v/=1024.;if v<1024.{return format!("{v:.1}{unit}");}}
    format!("{bytes}B")
}
fn norm(path:&Path)->String{path.to_string_lossy().replace('\\',"/").trim_end_matches('/').to_lowercase()}
fn under(path:&str,prefix:&str)->bool{path==prefix||path.strip_prefix(prefix).is_some_and(|t|t.starts_with('/'))}
fn reparse(m:&fs::Metadata)->bool{m.file_attributes()&0x400!=0}
fn local(path:&Path)->bool {
    if !path.is_absolute() || path.components().any(|c| matches!(c,Component::ParentDir)) {return false;}
    let Some(Component::Prefix(p))=path.components().next() else{return false};
    let Prefix::Disk(letter)=p.kind() else{return false};
    let name=norm(path);
    if name[2..].contains(':') || name.split('/').any(|s|s.ends_with([' ','.'])) {return false;}
    let root=[letter as u16,58,92,0];
    matches!(unsafe{GetDriveTypeW(root.as_ptr())},2|3|6)
}
#[link(name="kernel32")]
extern "system" {
    fn GetDriveTypeW(path:*const u16)->u32;
    fn GetLogicalDrives()->u32;
    fn GetDiskFreeSpaceExW(path:*const u16,available:*mut u64,total:*mut u64,free:*mut u64)->i32;
}
fn space(p:&Path)->Option<(u64,u64)> {
    use std::os::windows::ffi::OsStrExt;
    let root=p.ancestors().last()?;
    let wide=root.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let(mut available,mut total)=(0,0);
    (unsafe{GetDiskFreeSpaceExW(wide.as_ptr(),&mut available,&mut total,std::ptr::null_mut())}!=0).then_some((available,total))
}
fn system()->String{std::env::var("SystemDrive").unwrap_or_else(|_|"C:".into())}
fn drives()->Value{
    let bits=unsafe{GetLogicalDrives()};
    let mut list=vec![];
    for i in 0..26{
        if bits&(1<<i)==0{continue;}
        let drive=format!("{}:",(b'A'+i) as char);let path=PathBuf::from(format!("{drive}\\"));
        if !local(&path){continue;}
        if let Some((free,total))=space(&path){
            list.push(json!({"drive":drive,"root":path,"free":free,"total":total,"free_h":size(free),"total_h":size(total),"used":total.saturating_sub(free)}));
        }
    }
    json!({"drives":list,"sysdrive":system(),"is_admin":false,"has_winapp2":false})
}

struct Rule{info:Value,pattern:Regex,base:String}
fn glob(pat:&str)->Regex{
    let mut s=String::from("^");
    let mut chars=pat.chars().peekable();
    while let Some(ch)=chars.next(){match ch{
        '*' if chars.peek()==Some(&'*')=>{chars.next();if chars.peek()==Some(&'/'){chars.next();s.push_str("(?:.*/)?");}else{s.push_str(".*");}},
        '*'=>s.push_str("[^/]*"),'?'=>s.push_str("[^/]"),_=>s.push_str(&regex::escape(&ch.to_string()))
    }}
    Regex::new(&(s+"$")).expect("built-in glob")
}
static RULES:LazyLock<Vec<Rule>>=LazyLock::new(||{
    let sys=system().to_lowercase();
    let input:Vec<Value>=serde_json::from_str(include_str!("cleaner_rules.json")).unwrap();
    input.into_iter().map(|info|{
        let pat=py::text(&info["pattern"]).to_lowercase().replace("{users}",&format!("{sys}/users")).replace("{sys}",&sys);
        let base=pat.split(['*','?']).next().unwrap_or("").trim_end_matches('/').to_owned();
        let pattern=glob(&pat);
        Rule{info,pattern,base}
    }).collect()
});
fn matched(path:&str,mtime:SystemTime,deep:bool)->Option<usize>{
    let age=mtime.elapsed().unwrap_or_default();
    RULES.iter().enumerate().filter(|(_,r)|{
        let key=r.info["id"].as_str().unwrap_or("");
        // Installer archives need a keep-latest comparison; never offer them as ordinary files.
        if matches!(key,"recycle-bin"|"electron-dist-old"|"py-venv") || r.info["needs_admin"]==true || r.info["match_file"]==false {return false;}
        if r.base.is_empty()&&!deep{return false;}
        if !path.starts_with(&r.base) || !r.pattern.is_match(path){return false;}
        if r.base.is_empty() && (path.contains("/appdata/") || path.contains("/.cache/")) {return false;}
        age>=Duration::from_secs(r.info["min_age_days"].as_u64().unwrap_or(0)*86400)
    }).max_by_key(|(_,r)|match r.info["risk"].as_str(){Some("caution")=>2,Some("review")=>1,_=>0}).map(|(i,_)|i)
}

fn forbidden(p:&Path)->bool{
    let leaf=p.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    leaf.starts_with("_mei") || leaf.starts_with("pyinstaller-") || leaf.starts_with(".env") ||
    matches!(leaf.as_str(),"windows"|"program files"|"program files (x86)"|"programdata"|"system volume information"|"$recycle.bin"|".git"|".svn"|".ssh"|".gnupg"|".aws"|".azure"|".kube"|".codex"|".claude"|".agents"|".gemini"|".hermes"|".antigravity-ide"|".openclaw"|".workbuddy"|".zcode"|".qoder"|".trae"|".roo"|".kiro"|".cc-switch"|".commandcode"|"codex-runtimes"|"opencode"|".openclaw-autoclaw"|".trae-cn"|".continue"|".augment"|".codeium"|".qwen"|".cherrystudio"|"credentials"|"config.json"|"auth.json"|"cookies"|"login data"|"local state"|"bookmarks"|"wallet.dat") ||
    leaf.ends_with(".pem")||leaf.ends_with(".key")||leaf.ends_with(".pfx")||leaf.ends_with(".kdbx")
}
fn marked(p:&Path)->bool{
    [".noclean",".cleanerignore",".git","AGENTS.md","GEMINI.md","CLAUDE.md"].iter()
        .any(|s|match fs::symlink_metadata(p.join(s)){Err(e) if e.kind()==io::ErrorKind::NotFound=>false,_=>true})
}
fn allowed(p:&Path,deny:&[String])->bool{
    local(p)&&!deny.iter().any(|d|under(&norm(p),d))&&p.ancestors().all(|a|{
        !forbidden(a)&&fs::symlink_metadata(a).is_ok_and(|m|!reparse(&m)&&(!m.is_dir()||!marked(a)))
    })
}
#[derive(Clone)]
struct File {path:PathBuf, bytes:u64, changed:SystemTime, created:SystemTime, rule:usize}
impl File{
    fn same(&self,deny:&[String])->bool{
        if !allowed(&self.path,deny){return false;}
        fs::symlink_metadata(&self.path).is_ok_and(|m|m.is_file()&&!reparse(&m)&&m.len()==self.bytes&&m.modified().ok()==Some(self.changed)&&m.created().ok()==Some(self.created))
    }
    fn view(&self,selected:bool)->Value{
        let r=&RULES[self.rule].info;
        json!({"path":self.path,"is_dir":false,"size":self.bytes,"size_h":size(self.bytes),"selected":selected,
            "mtime":self.changed.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs_f64(),
            "risk":r["risk"],"risk_name":r["risk_name"],"category":r["category"],"category_name":r["category_name"],
            "rule_id":r["id"],"title":r["title"],"description":r["description"],"owner_app":r["title"],"purpose":r["description"],
            "advice":if r["risk"]=="safe" {"核对路径后可移至回收站"}else{"请确认用途和重建成本"}})
    }
}
#[derive(Default)]
struct Scan{
    roots:Vec<PathBuf>,files:Vec<File>,selected:BTreeSet<String>,total:u64,count:u64,skipped:u64,elapsed:f64,limited:bool,
    dirs:BTreeMap<PathBuf,u64>,preview:BTreeSet<String>,
}
impl Scan{
    fn visit(&mut self,deep:bool,deny:&[String],update:impl Fn(u64)){
        let mut pending=self.roots.clone();
        let start=Instant::now();
        while let Some(dir)=pending.pop(){
            if dir.components().count()>80||!allowed(&dir,deny){self.skipped+=1;continue;}
            let Ok(entries)=fs::read_dir(&dir) else{self.skipped+=1;continue};
            for e in entries {
                let Ok(e)=e else{self.skipped+=1;continue};
                let path=e.path();
                if forbidden(&path)||path.to_str().is_none(){continue;}
                let s=norm(&path);
                if deny.iter().any(|p|under(&s,p)){continue;}
                let Ok(m)=e.metadata() else{self.skipped+=1;continue};
                if reparse(&m){self.skipped+=1;continue;}
                if m.is_dir(){
                    if deep || RULES.iter().any(|r|!r.base.is_empty()&&(under(&s,&r.base)||under(&r.base,&s))){pending.push(path);}
                    continue;
                }
                if !m.is_file(){continue;}
                self.count+=1;self.total+=m.len();
                *self.dirs.entry(dir.clone()).or_default()+=m.len();
                if self.count%250==0{update(self.count);}
                if let (Ok(changed),Ok(created))=(m.modified(),m.created()){
                    if let Some(rule)=matched(&s,changed,deep){
                        self.files.push(File{path,bytes:m.len(),changed,created,rule});
                    }
                }
                if self.files.len()>=6000||self.count>=2_000_000{self.limited=true;break;}
            }
            if self.limited{break;}
        }
        self.files.sort_by_key(|f|(RULES[f.rule].info["risk"]!="safe",std::cmp::Reverse(f.bytes)));
        self.elapsed=start.elapsed().as_secs_f64();
    }
    fn result(&self)->Value{
        let mut total=0;let mut chosen=0;let mut categories=json!({});let mut risks=json!({});
        let rows=self.files.iter().map(|f|{
            let on=self.selected.contains(&norm(&f.path));
            total+=f.bytes;if on{chosen+=f.bytes;}
            let r=&RULES[f.rule].info;
            for (stats,key) in [(&mut categories,"category_name"),(&mut risks,"risk_name")]{
                let item=&mut stats[py::text(&r[key])];
                let bytes=item["size"].as_u64().unwrap_or_default()+f.bytes;
                *item=json!({"count":item["count"].as_u64().unwrap_or_default()+1,"size":bytes,"size_h":size(bytes)});
            }
            f.view(on)
        }).collect::<Vec<_>>();
        let mut dirs=self.dirs.iter().collect::<Vec<_>>();dirs.sort_by_key(|(_,n)|std::cmp::Reverse(**n));
        let top=dirs.into_iter().take(30).map(|(p,n)|json!([size(*n),p])).collect::<Vec<_>>();
        json!({"roots":self.roots,"total_size":self.total,"total_size_h":size(self.total),"nfiles":self.count,"elapsed":self.elapsed,
            "skipped":self.skipped,"limited":self.limited,"top_dirs":top,"summary":{"count":rows.len(),"total_size":total,"total_size_h":size(total),
            "total_selected":chosen,"total_selected_h":size(chosen),"by_category":categories,"by_risk":risks},"candidates":rows})
    }
}

#[derive(Default)]
struct State{
    scan:Option<Scan>,scanning:bool,progress:String,cleaning:Value,report:Value,error:Option<String>,
}
pub struct Cleaner { state:Mutex<State>, protected:PathBuf }
impl Cleaner{
    pub fn new(root:&Path)->Self{Self{state:Mutex::default(),protected:root.join("diskcleaner/protected_paths.json")}}
    /// Drops cached disk scan results and reports from RAM when the module is uninstalled.
    pub fn release_memory(&self){
        let mut s=self.lock();
        if !s.scanning { *s=State::default(); }
    }
    fn lock(&self)->MutexGuard<'_,State>{self.state.lock().unwrap_or_else(|e|e.into_inner())}
    fn paths(&self)->Result<Vec<String>,&'static str>{
        match fs::read(&self.protected){
            Err(e) if e.kind()==io::ErrorKind::NotFound=>Ok(vec![]),
            Ok(bytes)=>serde_json::from_slice::<Value>(&bytes).ok().and_then(|v|
                v["paths"].as_array()?.iter().map(|x|x.as_str().filter(|s|!s.is_empty()).map(String::from)).collect())
                .ok_or("保护列表损坏，已中止"),
            Err(_)=>Err("无法读取保护列表，已中止"),
        }
    }
    fn deny(&self)->Result<Vec<String>,&'static str>{
        let mut out=self.paths()?.iter().map(|s|norm(Path::new(s))).collect::<Vec<_>>();
        for k in ["HF_HOME","HUGGINGFACE_HUB_CACHE","TORCH_HOME","UV_CACHE_DIR","PIP_CACHE_DIR","NPM_CONFIG_CACHE","CARGO_HOME","GRADLE_USER_HOME"]{
            if let Some(p)=std::env::var_os(k).filter(|s|!s.is_empty()){out.push(norm(Path::new(&p)));}
        }
        if let Some(p)=std::env::current_exe().ok().and_then(|p|p.parent().map(PathBuf::from)){out.push(norm(&p));}
        Ok(out)
    }

    pub fn answer(self:&Arc<Self>,method:&str,path:&str,body:Value)->Reply{
        let mut state=self.lock();
        let s=&mut *state;
        let busy=s.scanning||s.cleaning["running"]==true;
        match (method,path){
            ("GET","drives")=>ok(drives()),
            ("GET","rules")=>ok(json!({"rules":RULES.iter().map(|r|&r.info).collect::<Vec<_>>(),"count":RULES.len()})),
            ("GET","protected_paths")=>match self.paths(){Ok(v)=>ok(json!({"paths":v})),Err(e)=>fail(409,e)},
            ("GET","status")=>ok(json!({"scanning":s.scanning,"scan_progress":s.progress,"cleaning":s.cleaning,
                "error":s.error,"has_result":s.scan.is_some(),"candidate_count":s.scan.as_ref().map_or(0,|x|x.files.len())})),
            ("GET","result")=>s.scan.as_ref().map_or_else(||fail(400,"尚未扫描"),|scan|ok(scan.result())),
            ("GET","report")=>if s.report.is_null(){ok(json!({"error":"尚无清理报告"}))}else{ok(s.report.clone())},
            ("POST",_) if busy=>fail(409,"已有扫描或清理正在运行"),
            ("POST","protect_path")=>{
                let mut paths=match self.paths(){Ok(v)=>v,Err(e)=>return fail(409,e)};
                let p=PathBuf::from(py::text(&body["path"]));
                if !local(&p) || p.parent().is_none(){return fail(400,"需要本机绝对目录或文件");}
                let key=norm(&p);
                paths.retain(|s|norm(Path::new(s))!=key);
                if body["action"]=="add"{paths.push(p.display().to_string());}else if body["action"]!="remove"{return fail(400,"无效操作");}
                if self.protected.exists(){
                    if let Ok(bytes)=fs::read(&self.protected){
                        if py::replace_file(&self.protected.with_extension("json.bak"),&bytes).is_err(){return fail(409,"保护列表备份失败");}
                    }else{return fail(409,"无法备份保护列表");}
                }
                if py::replace_file(&self.protected,&serde_json::to_vec_pretty(&json!({"paths":paths})).unwrap()).is_err(){return fail(409,"无法保存保护列表");}
                let mut removed=0;
                if let Some(scan)=&mut s.scan{
                    scan.preview.clear();
                    if body["action"]=="add"{
                        let n=scan.files.len();
                        scan.files.retain(|f|!under(&norm(&f.path),&key));
                        removed=n-scan.files.len();
                    }
                }
                ok(json!({"ok":true,"paths":paths,"removed_candidates":removed,"message":"保护列表已更新"}))
            }
            ("POST","scan")=>{
                let deny=match self.deny(){Ok(v)=>v,Err(e)=>return fail(409,e)};
                let deep=body["deep"]==true;
                let mut roots:Vec<PathBuf>=vec![];
                let entries=body["roots"].as_array().map(Vec::as_slice).unwrap_or_else(||std::slice::from_ref(&body["root"]));
                for r in entries{
                    let Some(raw)=r.as_str() else{return fail(400,"无效目录")};
                    let p=PathBuf::from(if raw.len()==2&&raw.ends_with(':'){format!("{raw}\\")}else{raw.into()});
                    if !allowed(&p,&deny)||!p.is_dir(){return fail(400,"目录无效、受保护或包含重解析点");}
                    let key=norm(&p);
                    if !roots.iter().any(|r|under(&key,&norm(r))){
                        roots.retain(|r|!under(&norm(r),&key));roots.push(p);
                    }
                }
                if roots.is_empty(){return fail(400,"请选择扫描目录");}
                *s=State{scanning:true,progress:"正在准备".into(),..State::default()};
                let reply=ok(json!({"ok":true,"roots":roots}));
                let this=self.clone();
                std::thread::spawn(move||{
                    let result=std::panic::catch_unwind(||{
                        let mut scan=Scan{roots,..Scan::default()};
                        scan.visit(deep,&deny,|n|this.lock().progress=format!("已检查 {n} 个文件"));
                        scan
                    });
                    let mut state=this.lock();
                    state.scanning=false;
                    match result{
                        Ok(scan)=>{state.progress=format!("已检查 {} 个文件",scan.count);state.scan=Some(scan);}
                        Err(_)=>state.error=Some("扫描异常中止".into()),
                    }
                });
                reply
            }
            ("POST","select"|"clean")=>{
                let Some(scan)=&mut s.scan else{return fail(400,"尚未扫描")};
                let Some(paths)=body["paths"].as_array().filter(|xs|!xs.is_empty()) else{return fail(400,"必须明确选择候选路径")};
                let keys=paths.iter().filter_map(Value::as_str).map(|p|norm(Path::new(p))).collect::<BTreeSet<_>>();
                let selected=scan.files.iter().filter(|f|keys.contains(&norm(&f.path))).cloned().collect::<Vec<_>>();
                if selected.len()!=paths.len()||keys.len()!=paths.len(){return fail(400,"存在重复路径或非本轮候选");}
                if path=="select"{
                    let Some(on)=body["selected"].as_bool() else{return fail(400,"未指定选择状态")};
                    scan.preview.clear();
                    for k in &keys{if on{scan.selected.insert(k.clone());}else{scan.selected.remove(k);}}
                    return ok(json!({"ok":true,"changed":keys.len()}));
                }
                let dry=body["dry_run"].as_bool().unwrap_or(true);
                if !dry&&(keys!=scan.preview||body["confirm"]!=true){return fail(409,"请先预览相同的候选并确认");}
                scan.preview.clear();
                s.report=Value::Null;
                s.cleaning=json!({"running":true,"done":0,"total":selected.len(),"current":""});
                let this=self.clone();
                std::thread::spawn(move||{
                    let result=std::panic::catch_unwind(||this.clean(&selected,dry));
                    let mut state=this.lock();
                    state.cleaning["running"]=false.into();
                    match result{
                        Ok((report,done))=>{
                            if let Some(scan)=&mut state.scan{
                                if dry&&done==keys{scan.preview=keys;}
                                if !dry{scan.files.retain(|f|!done.contains(&norm(&f.path)));}
                            }
                            state.report=report;
                        }
                        Err(_)=>state.report=json!({"error":"清理异常中止，请核实实际文件状态"}),
                    }
                });
                ok(json!({"ok":true,"submitted":paths.len(),"dry_run":dry}))
            }
            _=>fail(404,"未知操作")
        }
    }
    fn clean(&self,files:&[File],dry:bool)->(Value,BTreeSet<String>){
        let mut done=BTreeSet::new();
        let mut bytes=0;
        let mut rows=vec![];
        let mut before=BTreeMap::new();
        for f in files{
            if let Some(root)=f.path.ancestors().last(){
                before.entry(root.to_path_buf()).or_insert_with(||space(root).map(|p|p.0));
            }
        }
        for (i,f) in files.iter().enumerate(){
            let result=match self.deny(){
                Ok(deny) if f.same(&deny)=>if dry{Ok("预览")}else{recycle(&f.path).map(|_|"已移至回收站")},
                _=>Err("文件已变化或命中保护，已跳过".to_owned()),
            };
            if result.is_ok(){bytes+=f.bytes;done.insert(norm(&f.path));}
            let action=if result.is_err(){"skipped"}else if dry{"dry_run"}else{"trashed"};
            let note=result.map(str::to_owned).unwrap_or_else(|e|e);
            rows.push(json!({"path":f.path,"size":f.bytes,"action":action,"note":note}));
            let mut state=self.lock();
            state.cleaning["done"]=(i+1).into();state.cleaning["current"]=json!(f.path);
        }
        let mut deltas=json!({});
        let mut physical=0i128;
        for (root,old) in before{
            if let (Some(old),Some((new,_)))=(old,space(&root)){
                let diff=new as i128-old as i128;physical+=diff;
                deltas[root.display().to_string()]=json!({"before":old,"after":new,"delta":diff});
            }
        }
        let report=json!({"dry_run":dry,"results":rows,"total_freed":bytes,"total_freed_h":size(bytes),
            "physical_freed":physical,"disk_deltas":deltas,"total_skipped":files.len()-done.len(),"total_failed":0,
            "cleaned_candidates":if dry{Vec::new()}else{done.iter().cloned().collect::<Vec<_>>()}});
        (report,done)
    }
}

fn recycle(p:&Path)->Result<(),String>{
    use windows::{core::HSTRING,Win32::{System::Com::*,UI::Shell::*}};
    // No fallback to an unlink or recursive delete.
    unsafe{
        CoInitializeEx(None,COINIT_APARTMENTTHREADED).ok().map_err(|e|e.to_string())?;
        let result=(||->windows::core::Result<bool>{
            let op:IFileOperation=CoCreateInstance(&FileOperation,None,CLSCTX_INPROC_SERVER)?;
            op.SetOperationFlags(FOFX_RECYCLEONDELETE|FOFX_ADDUNDORECORD|FOF_ALLOWUNDO|FOF_SILENT|FOF_NOERRORUI|FOFX_EARLYFAILURE)?;
            let item:IShellItem=SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()),None)?;
            op.DeleteItem(&item,None)?;
            op.PerformOperations()?;
            Ok(!op.GetAnyOperationsAborted()?.as_bool())
        })();
        CoUninitialize();
        match result{
            Ok(true) if matches!(p.try_exists(),Ok(false))=>Ok(()),
            Err(e)=>Err(format!("回收站操作失败：{e}")),
            _=>Err("回收站未确认移除".into())
        }
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn rule_scope_and_age(){
        let sys=system().to_lowercase();
        let path=format!("{sys}/users/example/appdata/local/temp/cache.bin");
        let now=SystemTime::now();
        assert!(matched(&path,now,false).is_none());
        let id=matched(&path,now-Duration::from_secs(8*86400),false).unwrap();
        assert_eq!(RULES[id].info["id"],"user-temp");
        assert!(matched("f:/project/file.pyc",now,false).is_none());
        assert_eq!(RULES[matched("f:/project/file.pyc",now,true).unwrap()].info["risk"],"review");
        assert!(matched("f:/project/file.pyc.bak",now,true).is_none());
    }
    #[test] fn prefix_is_component_bounded(){
        assert!(!under("f:/abc","f:/a"));assert!(under("f:/a/log","f:/a"));
        assert!(forbidden(Path::new(".env.local")));
        assert!(!local(Path::new(r"\\host\share\a")));
        assert!(!local(Path::new(r"C:\safe\..\x")));
    }
}
