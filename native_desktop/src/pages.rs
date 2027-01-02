//! Native controls shared by the phase-three pages. Network I/O stays off the UI thread.
use super::{fetch, post, services, MainWindow, Reply, Task, QueuedTask};
use serde_json::{Value, json};
use slint::{ComponentHandle, Global, Model, ModelRc, SharedString};
use std::sync::mpsc::Sender;

pub fn web_url(s:&str)->bool {
    if s.len()>4096 || s.contains(['\\','"']) || s.chars().any(|c|c.is_control()||c.is_whitespace()){return false;}
    s.strip_prefix("https://").or_else(||s.strip_prefix("http://"))
        .and_then(|rest|rest.split(['/', '?', '#']).next()).is_some_and(|host|!host.is_empty()&&!host.contains('@'))
}
#[cfg(windows)]
pub(crate) fn open(url:&str)->bool {
    use windows_sys::Win32::UI::{Shell::ShellExecuteW,WindowsAndMessaging::SW_SHOWNORMAL};
    use std::ptr::{null,null_mut};
    if !web_url(url){return false;}
    let wide=|s:&str|s.encode_utf16().chain([0]).collect::<Vec<_>>();
    unsafe {ShellExecuteW(null_mut(),wide("open").as_ptr(),wide(url).as_ptr(),null(),null(),SW_SHOWNORMAL) as usize>32}
}
#[cfg(not(windows))]
pub(crate) fn open(_: &str)->bool {false}

fn strings(items:impl IntoIterator<Item=String>)->ModelRc<SharedString>{
    items.into_iter().map(SharedString::from).collect::<Vec<_>>().as_slice().into()
}
fn text(v:&Value)->&str{v.as_str().unwrap_or_default()}
fn at(list:ModelRc<SharedString>,i:i32)->String{list.row_data(i as usize).unwrap_or_default().to_string()}

// The first nine choices retain the original navigation indexes and alias checks.
fn boards(data:&Value)->Vec<(String,String)> {
    let mut list:Vec<_>=["AA 综合","Arena 文本","LiveBench","Arena 视觉","Arena 编程","Arena 数学","Arena 创意写作","Arena 文档","Vals 指数"]
        .iter().enumerate().map(|(i,n)|(services::rank_key(i as i32).to_owned(),n.to_string())).collect();
    let mut add=|id:&str,name:String|{
        if !id.is_empty() && id.len()<=128 && id.bytes().all(|b|b.is_ascii_alphanumeric()||b"_-.".contains(&b))
            && !name.trim().is_empty() && !list.iter().any(|p|p.0==id){list.push((id.into(),name));}
    };
    for (key,name) in [("aa_coding_agent","AA 编程 Agent"),("aa_cyber","AA 网络安全"),("livecodebench","LiveCodeBench"),
        ("overall","开源热度总榜"),("coding","代码模型热度"),("opensource","开源生态"),("efficiency","性价比与上下文")] {
        add(key,name.into());
    }
    for dim in data["capability_dimensions"].as_array().into_iter().flatten(){
        let key=text(&dim["key"]);
        let name=dim["label"].as_str().or_else(||dim["english"].as_str()).unwrap_or(key);
        if !key.is_empty(){add(&format!("cap_{key}"),format!("能力 · {name}"));}
    }
    let sources=&data["source_categories"];
    for (group,label) in [("arena","Arena"),("livebench","LiveBench"),("vals","Vals"),("seal","SEAL"),
        ("video","视频"),("image","生图"),("audio","音频"),("multimodal","多模态")] {
        for item in sources[group].as_array().or_else(||sources["media"][group].as_array()).into_iter().flatten(){
            add(text(&item["id"]),format!("{label} · {}",text(&item["name"])));
        }
    }
    list
}
fn set_boards(u:&MainWindow,data:&Value){
    let list=boards(data);
    u.set_board_ids(strings(list.iter().map(|p|p.0.clone())));
    u.set_board_names(strings(list.into_iter().map(|p|p.1)));
    crate::ai_epic::sync_rankings(u);
}
pub fn board_id(u:&MainWindow)->String {at(u.get_board_ids(),u.get_choice())}
pub fn rankings(data:&Value,key:&str,index:i32)->Result<services::Listing,&'static str>{
    if index<9 {return services::Page::Rankings.decode_selection(data,index);}
    if key.is_empty() || text(&data["category"])!=key {return Err("当前后端不支持所选榜单，未显示替代榜");}
    services::Page::Rankings.decode(data)
}

pub fn epic_info(u:&MainWindow,data:&Value){
    u.set_epic_auto(data["auto"].as_bool().map_or(-1,i32::from));
    u.set_epic_running(data["claiming"]["running"]==true);
    let logs=data["claiming"]["progress"].as_array().into_iter().flatten().map(|v|{
        let state=match text(&v["status"]){
            "pending"=>"等待中","failed"=>"失败","claimed"=>"已领取","owned"=>"已拥有",
            "skip_region"=>"区域不可用","skip_base"=>"需要本体","skip_priced"=>"暂不可领",
            "abort_price"=>"价格异常","rate_limited"=>"24h 领取受限",
            s=>s
        };
        format!("{}　{state}",text(&v["title"]))
    }).collect::<Vec<_>>();
    u.set_epic_progress(logs.join("\n").into());
    u.set_epic_count(data["current"].as_array().into_iter().flatten()
        .filter(|v| v["optOut"]!=true && matches!(text(&v["status"]),"attempted"|"unclaimed") && services::epic_claim_request(text(&v["id"])).is_ok()).count() as i32);
    let mut failed_names=Vec::new();
    if let Some(errs)=data["sourceErrors"].as_object() {
        for (k,label) in [("mobile","手游限免"),("sale","0元促销"),("extra","加码好礼")] {
            if errs.get(k).and_then(Value::as_str).is_some_and(|s|!s.is_empty()) { failed_names.push(label); }
        }
    }
    let notice=if failed_names.is_empty(){String::new()}else{format!("部分扩展源未就绪（{}），其余正常",failed_names.join("、"))};
    crate::AiEpicState::get(u).set_epic_source_notice(notice.into());
}
pub fn filter_epic(u:&MainWindow){
    let tab=u.get_epic_tab();
    let rows=u.get_epic_rows().iter().filter(|e|match tab {
        1=>e.sub=="即将上线",2=>e.sub=="领取记录",_=>e.sub.starts_with("当前免费")
    }).collect();
    super::show_panel_rows(u,super::model(rows));
}
pub enum Epic { Refresh, Claim(Vec<String>), Auto(bool), OptOut(Vec<String>, bool) }
impl Epic {
    fn request(&self)->Result<(&'static str,Value),&'static str>{
        Ok(match self {
            Self::Refresh=>("/api/games/epic/refresh",json!({})),
            Self::Auto(on)=>("/api/games/epic/auto",json!({"enabled":on})),
            Self::Claim(ids)=>{
                if ids.is_empty()||ids.iter().any(|s|services::epic_claim_request(s).is_err()){return Err("领取列表无效");}
                ("/api/games/epic/claim",json!({"offerIds":ids}))
            }
            Self::OptOut(ids,opt_out)=>("/api/games/epic/optout",services::epic_optout_request(ids,*opt_out)?),
        })
    }
    pub fn run(&self,http:&ureq::Agent,port:u16,demo:bool,store:&mut Value)->Result<Reply,&'static str>{
        let (route,body)=self.request()?;
        let msg=if demo{
            match self {
                Self::Auto(on)=>store["auto"]=json!(on),
                Self::OptOut(ids,opt_out)=>{
                    for row in store["current"].as_array_mut().into_iter().flatten().filter(|v|ids.iter().any(|id|id==text(&v["id"]))) {
                        row["optOut"]=json!(opt_out);
                    }
                }
                Self::Claim(ids)=>{
                    let mut history=vec![];
                    for row in store["current"].as_array_mut().into_iter().flatten().filter(|v|ids.iter().any(|id|id==text(&v["id"]))) {
                        row["status"]=json!("claimed");
                        history.push(json!({"title":row["title"],"offerId":row["id"],"claimedAt":"演示时间","method":"模拟"}));
                    }
                    if let Some(h)=store["history"].as_array_mut(){h.splice(0..0,history);}
                }
                Self::Refresh=>{}
            }
            "已模拟操作，未请求 Epic".to_owned()
        } else {
            let ack=post(http,port,route,&body)?;
            if ack["ok"]!=true || matches!(self,Self::Claim(_))&&ack["started"]!=true {
                return Ok(Reply::Notice(format!("操作未成功 · {}",ack["reason"].as_str().or_else(||ack["error"].as_str()).unwrap_or("后台未确认").chars().take(100).collect::<String>())));
            }
            match self {Self::Auto(_)=>"已更新自动领取",Self::Refresh=>"已检测免费活动",Self::Claim(_)=>"领取流程已启动",Self::OptOut(_,on)=>if *on{"已标记为不领取"}else{"已恢复领取"}}.into()
        };
        let data=if demo {store.clone()}else{fetch(http,port,"/api/games/epic").map_err(|_|"操作已提交，状态读取失败，请刷新核实")?};
        if let Self::Auto(on)=self {if data["auto"]!=*on{return Err("自动领取开关未确认，请刷新核实");}}
        Ok(Reply::EpicState(services::Page::Epic.decode(&data)?,data,msg))
    }
}

pub fn result_for_engine(engine:i32,text:&str,to:i32,http:&ureq::Agent,port:u16,demo:bool)->Result<Reply,&'static str>{
    let mut body=services::translation(text,to)?;
    let key=engine_key(engine)?;
    body["engine"]=json!(key);
    let data=if demo{json!({"engine":key,"to":body["to"],"translation":"演示译文（未访问服务）"})}
        else{post(http,port,"/api/translate",&body)?};
    let result=if engine==0 {services::translation_result(&data,&body["to"])?}else{services::engine_result(&data,&body["to"],key)?};
    let duration=data["ms"].as_u64().map(|n|format!(" · {n} ms")).unwrap_or_default();
    Ok(Reply::Translated(result,format!("翻译完成 · {}{duration}",["本地引擎","云端翻译","自定义 API"][engine as usize])))
}
fn engine_key(i:i32)->Result<&'static str,&'static str> {
    ["local","cloud","api"].get(i as usize).copied().ok_or("未知翻译引擎")
}
pub fn clip_key(data:&Value)->String {
    let key=text(&data["hotkeys"]["clip"]);
    let status=if data["captured"]!=true {"未报告"}else{match data["status"]["clip"].as_bool(){Some(true)=>"已注册",Some(false)=>"冲突",None=>"未报告"}};
    if key.is_empty() {"唤起快捷键未配置".into()}else{format!("{key} · {status}")}
}

pub enum Command {
    Feed, Rank, RankCheck, Settings(Value), Local(&'static str,Value),
}
impl Command {
    pub fn page(&self)->i32 {match self {Self::Feed=>3,Self::Rank|Self::RankCheck=>4,_=>10}}
    pub fn run(self,http:&ureq::Agent,port:u16,demo:bool)->Result<Reply,&'static str>{
        let send=|route:&str,body:&Value|->Result<Value,&'static str>{
            let v=if demo {json!({"ok":true,"started":true,"config":body})} else {post(http,port,route,body)?};
            if v["ok"]!=true {return Err(if v["cancelled"]==true {"操作已取消"}else{"后台未确认操作，请核对当前状态"});}
            Ok(v)
        };
        match self {
            Self::Feed=>{send("/api/ai/news/refresh",&json!({}))?; Ok(Reply::Refresh("已提交抓取，稍后重读快讯缓存",true))}
            Self::Rank=>{send("/api/ai/rankings/refresh",&json!({}))?; Ok(Reply::Refresh("榜单抓取中，保留当前缓存",true))}
            Self::RankCheck=>{
                let state:Value=if demo {json!({"running":false})} else {fetch(http,port,"/api/ai/rankings/refresh/status")?};
                let running=state["running"].as_bool().ok_or("未获取到榜单任务状态")?;
                Ok(Reply::Refresh(if running {"正在更新榜单"}else if !text(&state["error"]).is_empty() {"部分来源更新失败，请核对缓存时间"}else{"抓取结束"},running))
            }
            Self::Settings(body)=>{
                let ack=send("/api/translate/config",&body)?;
                if body.as_object().unwrap().iter().any(|(k,v)|ack["config"][k]!=*v){return Err("引擎设置回读不一致");}
                Ok(Reply::Notice("已保存默认翻译引擎和填写的设置".into()))
            }
            Self::Local(action,body)=>{
                let path="/api/translate/local/";
                let mut msg="已读取本地模型状态";
                if action=="pick"{
                    let reply=send(&format!("{path}pick"),&body)?;
                    if demo {return Ok(Reply::Notice("演示模式不打开文件选择器".into()));}
                    let picked=text(&reply["path"]);
                    if picked.is_empty(){return Err("未选择文件");}
                    let patch=match text(&body["kind"]){"dir"=>json!({"local_models_dir":picked}),"runtime_exe"=>json!({"local_runtime_path":picked}),_=>json!({"add_custom_model":picked})};
                    send(&format!("{path}select"),&patch)?;
                    msg="已更新本地路径";
                }else if action!="status"{
                    let ack=send(&format!("{path}{action}"),&body)?;
                    msg=if !text(&ack["warning"]).is_empty() {"已保存，但服务未重启，请检查模型和运行时"}else{"请求已提交，当前状态如下"};
                }
                let data:Value=if demo {
                    json!({"ok":true,"provider":"managed","active_display":"示例模型","running":true,"backend_state":"running",
                        "runtime":{"found":true},"local_models":[{"name":"示例模型","path":"demo.gguf","size_gb":2.1}],
                        "hardware":{"ram_gb":16,"short_gpu":"示例 GPU","vram_gb":8,"recommended_backend":"vulkan"},
                        "recommended":[{"id":"demo","name":"本地翻译示例","fit":"recommended","size_gb":2.1}],"config":{"trans_engine":"local","ngl":99,"threads":6,"ctx":4096}})
                }else{fetch(http,port,"/api/translate/local/status?probe=1")?};
                if data["ok"]!=true{return Err("本地模型状态不可用");}
                Ok(Reply::Local(data,msg))
            }
        }
    }
}
pub fn local_view(u:&MainWindow,v:&Value){
    let cfg=&v["config"];
    let label=match text(&cfg["trans_engine"]){"cloud"=>"云端","api"=>"自定义 API","local"=>"本地",_=>"未知"};
    let service=if v["running"]==true {"运行中"}else if v["backend_state"]=="starting" {"启动中"}else{"未就绪"};
    let runtime=if v["runtime"]["found"]==true {"已安装"}else{"未发现"};
    let current=text(&v["active_display"]);
    u.set_local_status(format!("默认引擎 · {label}    {}  {}  {service}    llama.cpp {runtime}\n{}",text(&v["provider"]),current,text(&v["ready_error"])).into());
    let mut choices=vec![];
    for item in v["local_models"].as_array().into_iter().flatten(){
        if let Some(path)=item["path"].as_str().filter(|s|!s.is_empty()){
            choices.push((format!("GGUF · {}  {} GB",text(&item["name"]),item["size_gb"]),format!("managed:{path}")));
        }
    }
    for provider in ["ollama","lmstudio"]{
        for item in v["external"][provider]["models"].as_array().into_iter().flatten(){
            if let Some(name)=item["name"].as_str(){choices.push((format!("{provider} · {name}"),format!("{provider}:{name}")));}
        }
    }
    u.set_model_names(strings(choices.iter().map(|p|p.0.clone())));
    u.set_model_keys(strings(choices.into_iter().map(|p|p.1)));
    u.set_model_index(-1);u.set_delete_model(false);
    let rec=v["recommended"].as_array().into_iter().flatten().filter(|v|v["id"].is_string()).collect::<Vec<_>>();
    u.set_rec_ids(strings(rec.iter().map(|v|text(&v["id"]).into())));
    u.set_rec_names(strings(rec.iter().map(|v|{
        let name=v["name"].as_str().unwrap_or(text(&v["id"]));
        let fit=match text(&v["fit"]) {"recommended"=>"推荐","ok"=>"可运行","tight"=>"资源紧张",_=>"适配未知"};
        let size=v["size_gb"].as_f64().map(|n|format!(" · {n} GB")).unwrap_or_default();
        let state=if v["installed"]==true {" · 已安装".into()}else{
            v["partial_percent"].as_f64().filter(|n|*n>0.).map(|n|format!(" · 可续传 {n}%")).unwrap_or_default()
        };
        format!("{name}{size} · {fit}{state}")
    })));
    let hw=&v["hardware"];
    let gb=|k:&str|hw[k].as_f64().filter(|n|*n>0.).map(|n|format!("{n} GB")).unwrap_or_else(||"未知".into());
    u.set_hardware_info(format!("{}   显存 {}   内存 {}   推荐后端 {}",text(&hw["short_gpu"]),gb("vram_gb"),gb("ram_gb"),
        hw["recommended_backend"].as_str().unwrap_or("未知")).into());
    let jobs=v["downloads"].as_object().into_iter().flatten().collect::<Vec<_>>();
    u.set_job_names(strings(jobs.iter().map(|(_,v)|format!("{}  {}  {}%",text(&v["name"]),text(&v["state"]),v["percent"]))));
    u.set_job_ids(strings(jobs.iter().map(|(id,_)|id.to_string())));
    u.set_local_params(format!("GPU 层 {}   线程 {}   上下文 {}   模板 {}",cfg["ngl"],cfg["threads"],cfg["ctx"],text(&v["effective_profile"])).into());
    u.set_local_dir(text(&v["models_dir"]).into());
}
fn command(u:&MainWindow,action:&str,arg:i32)->Result<Command,&'static str>{
    match (u.get_page(),action){
        (3,"news")=>return Ok(Command::Feed),
        (4,"rank")=>return Ok(Command::Rank),
        (4,"poll")=>return Ok(Command::RankCheck),
        (10,_)=>{}
        _=>return Err("页面已切换"),
    }
    let selection=at(u.get_model_keys(),u.get_model_index());
    let pair=||selection.split_once(':').ok_or("先选择模型");
    let required=|s:String|if s.is_empty(){Err("先选择项目")}else{Ok(s)};
    let mut config=json!({});
    let (path,value)=match action {
        "save"=>{
            config["trans_engine"]=json!(engine_key(u.get_engine())?);
            if u.get_engine()==2 {
                let url=u.get_api_url();
                if !url.is_empty(){
                    if !web_url(&url) || !(url.starts_with("https://") || url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:")) {return Err("请填写 HTTPS 或本机 API 地址");}
                    if u.get_api_secret().is_empty(){return Err("更换地址时请同时填写对应密钥");}
                    config["api_endpoint"]=json!(url.as_str());
                }
                for (k,v) in [("api_model",u.get_api_model()),("api_key",u.get_api_secret())]{if !v.is_empty(){config[k]=json!(v.as_str());}}
            }else if u.get_engine()==1 {
                if u.get_baidu_id().is_empty()!=u.get_baidu_secret().is_empty(){return Err("百度 APPID 和密钥需要同时填写");}
                if !u.get_baidu_id().is_empty(){config["baidu_appid"]=json!(u.get_baidu_id().as_str());config["baidu_key"]=json!(u.get_baidu_secret().as_str());}
            }
            return Ok(Command::Settings(config))
        }
        "status"=>("status",json!({})),
        "start"|"stop"|"restart"=>("toggle",json!({"action":action})),
        "gguf"|"dir"|"runtime_exe"=>("pick",json!({"kind":action})),
        "select"=>{
            let (provider,name)=pair()?;
            let field=match provider {"managed"=>"local_model","ollama"=>"local_ollama_model","lmstudio"=>"local_lmstudio_model",_=>return Err("未知模型来源")};
            config["local_provider"]=json!(provider);config[field]=json!(name);("select",config)
        }
        "tune"=>{
            for (key,v,min,max) in [("ngl",u.get_ngl(),0,999),("threads",u.get_threads(),1,64),("ctx",u.get_ctx(),512,131072)]{
                if !v.is_empty(){config[key]=json!(v.parse::<i32>().ok().filter(|n|(min..=max).contains(n)).ok_or("参数超出范围")?);}
            }
            for (key,v) in [("local_ollama_url",u.get_ollama_url()),("local_lmstudio_url",u.get_studio_url())]{
                if !v.is_empty(){if !web_url(&v){return Err("服务地址无效");} config[key]=json!(v.as_str());}
            }
            if !u.get_profile().is_empty(){config["local_model_profile"]=json!(u.get_profile().as_str());}
            if config==json!({}) {return Err("请先填写要更改的参数");}
            ("select",config)
        }
        "download"=>("model/download",json!({"model_id":required(at(u.get_rec_ids(),arg))?})),
        "install"=>("runtime/install",json!({"backend":(["vulkan","cuda","cpu"].get(arg as usize).ok_or("选择后端")?)})),
        "cancel"=>("download/cancel",json!({"task_id":required(at(u.get_job_ids(),arg))?})),
        "delete" if u.get_delete_model() && pair()?.0=="managed"=>("model/delete",json!({"path":pair()?.1})),
        _=>return Err("操作不可用或尚未确认"),
    };
    Ok(Command::Local(path,value))
}

pub fn selected(u:&MainWindow,port:u16){
    u.set_item_link(Default::default());u.set_news_image(Default::default());u.set_has_picture(false);
    if !matches!(u.get_page(),3|6){return;}
    let Some(row)=u.get_panel_rows().iter().find(|r|r.key==u.get_panel_key()) else{return;};
    for meta in row.metrics.iter(){
        if meta.key=="url"{u.set_item_link(meta.value);}
        else if meta.key=="picture" && !u.get_demo() {
            let weak=u.as_weak();let revision=u.get_view_revision();let key=row.key.to_string();
            let url=format!("http://127.0.0.1:{port}/api/ai/image?u={}",services::enc(&meta.value));
            std::thread::spawn(move||{
                use std::io::Read;
                use base64::Engine;
                static IN_FLIGHT:std::sync::atomic::AtomicUsize=std::sync::atomic::AtomicUsize::new(0);
                use std::sync::atomic::Ordering::Relaxed;
                if IN_FLIGHT.fetch_add(1,Relaxed)>=3 {IN_FLIGHT.fetch_sub(1,Relaxed);return;}
                let load=||{
                    let client:ureq::Agent=ureq::Agent::config_builder().timeout_global(Some(std::time::Duration::from_secs(8))).max_redirects(0).proxy(None).build().into();
                    let mut resp=client.get(&url).call().ok()?;
                    let mut bytes=vec![];
                    resp.body_mut().as_reader().take(super::MAX_BODY+1).read_to_end(&mut bytes).ok()?;
                    if bytes.len() as u64>super::MAX_BODY{return None;}
                    let encoded=base64::engine::general_purpose::STANDARD.encode(bytes);
                    super::dash_cards::decode_image_data_url(&format!("data:image/jpeg;base64,{encoded}")).ok()
                };
                let image=load();
                IN_FLIGHT.fetch_sub(1,Relaxed);
                if let Some(img)=image{let _=weak.upgrade_in_event_loop(move|ui|{
                    if revision==ui.get_view_revision()&&ui.get_panel_key()==key.as_str(){
                        ui.set_news_image(super::dash_cards::rgba_to_slint_image(&img));ui.set_has_picture(true);
                    }
                });}
            });
        }
    }
}
pub fn apply(u:&MainWindow,reply:Reply,port:u16)->Reply{
    match reply{
        Reply::EpicState(list,data,note)=>{
            epic_info(u,&data);
            let (rows,stamp)=super::listing_to_entries(list);
            u.set_epic_rows(rows);filter_epic(u);selected(u,port);crate::ai_epic::sync_epic(u);
            u.set_panel_status(if note.is_empty(){format!("最近检测 · {stamp}")}else{note}.into());
        }
        Reply::Ranking(list,meta)=>{
            if u.get_choice()==0{set_boards(u,&meta);}
            return Reply::Listing(list)
        }
        Reply::Clips(list,key)=>{u.set_clip_key(key.into());return Reply::Listing(list)}
        Reply::Translated(t,status)=>{u.set_translation(t.into());u.set_panel_status(status.into());}
        Reply::Notice(msg)=>u.set_panel_status(msg.into()),
        Reply::Local(data,msg)=>{local_view(u,&data);u.set_panel_status(msg.into());}
        Reply::Refresh(msg,running)=>{
            u.set_feed_pending(running);
            u.set_feed_status(msg.into());
            if !running {u.invoke_refresh();}
        }
        other=>return other,
    }
    Reply::PageHandled
}
pub fn install(ui:&MainWindow,tx:&Sender<QueuedTask>,port:u16){
    ui.on_char_count(|s|s.chars().count() as i32);
    ui.on_translation_ready(|text| crate::tools_redesign::translation_ready(text.as_str()));
    set_boards(ui,&Value::Null);
    let weak=ui.as_weak();
    ui.on_epic_filter(move||if let Some(u)=weak.upgrade(){
        if u.get_page()==6{filter_epic(&u);selected(&u,port);}
    });
    let weak=ui.as_weak();
    ui.on_open_link(move||if let Some(u)=weak.upgrade(){
        if !matches!(u.get_page(),3|6) || u.get_item_link().is_empty(){return;}
        if u.get_demo(){u.set_panel_status("演示模式不打开外部网页".into());}
        else if !open(&u.get_item_link()){u.set_panel_status("无法打开链接".into());}
    });
    let weak=ui.as_weak();
    crate::AiEpicState::get(ui).on_open_briefing_url(move|url|if let Some(u)=weak.upgrade(){
        if u.get_page()!=2 || url.is_empty(){return;}
        if u.get_demo(){u.set_panel_status("演示模式不打开外部网页".into());}
        else if !open(&url){u.set_panel_status("无法打开链接".into());}
    });
    let weak=ui.as_weak();
    ui.on_copy_translation(move||if let Some(u)=weak.upgrade(){
        if u.get_page()!=10||u.get_translation().is_empty(){return;}
        if u.get_demo() {u.set_panel_status("已模拟复制".into());return;}
        #[cfg(windows)]
        u.set_panel_status(if super::selection::write_text(&u.get_translation()){"已复制译文"}else{"剪贴板不可用"}.into());
    });
    let weak=ui.as_weak();let queue=tx.clone();
    ui.on_page_action(move|action,index|if let Some(u)=weak.upgrade(){
        if u.get_busy(){return;}
        let cmd=match command(&u,&action,index){Ok(c)=>c,Err(e)=>{u.set_panel_status(e.into());return;}};
        if queue.send((u.get_view_revision(),Task::Command(cmd))).is_ok(){
            u.set_busy(true);u.set_delete_model(false);
            if action=="save"{u.set_api_secret(Default::default());u.set_baidu_secret(Default::default());}
        }
    });
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn board_menu_uses_cached_dimensions_and_nested_media(){
        let data=json!({"capability_dimensions":[{"key":"math","label":"数学"}],"source_categories":{"media":{"image":[{"id":"image__edit","name":"图像编辑"}]},"arena":[{"id":"bad&param","name":"bad"}]}});
        let list=boards(&data);
        assert!(list.iter().any(|p|p.0=="cap_math"));
        assert!(list.iter().any(|p|p.0=="image__edit"));
        assert!(!list.iter().any(|p|p.0.contains('&')));
        assert!(rankings(&json!({"category":"overall","data":null}),"image__edit",12).is_err());
    }
    #[test] fn news_and_epic_only_link_to_web_pages(){
        for bad in ["file:///C:/x","javascript:void(0)","https://","https://a@b","https://x\n"]{assert!(!web_url(bad));}
        let data=json!({"items":[{"title":"新闻","tags":["模型"],"source_url":"https://example.org","image":"file:///bad"}]});
        let row=services::Page::News.decode(&data).unwrap().rows.remove(0);
        assert!(row.detail.contains("#模型"));assert_eq!(row.metrics.len(),1);
    }
    #[test] fn epic_never_widens_an_empty_or_invalid_selection(){
        assert!(Epic::Claim(vec![]).request().is_err());
        assert!(Epic::Claim(vec!["bad id".into()]).request().is_err());
        assert_eq!(Epic::Claim(vec!["A".into(),"B".into()]).request().unwrap().1,json!({"offerIds":["A","B"]}));
        assert_eq!(Epic::Auto(false).request().unwrap().1,json!({"enabled":false}));
        assert_eq!(Epic::OptOut(vec!["A".into()],true).request().unwrap(),("/api/games/epic/optout",json!({"offerIds":["A"],"optOut":true})));
        assert!(Epic::OptOut(vec![],true).request().is_err());
        let mut demo_store=json!({"current":[{"id":"A","title":"Game A","status":"unclaimed"}],"upcoming":[],"history":[]});
        let http=ureq::Agent::new_with_defaults();
        let reply=Epic::OptOut(vec!["A".into()],true).run(&http,0,true,&mut demo_store).unwrap();
        assert!(matches!(reply,Reply::EpicState(ref l,_,_) if l.rows[0].tag=="已跳过"));
        let data=json!({"current":[{"id":"a","status":"claimed"}],"upcoming":[],"history":[{"offerId":"a","title":"A"}]});
        let list=services::Page::Epic.decode(&data).unwrap();
        assert_eq!(list.rows.len(),2);assert!(list.rows.iter().all(|r|r.subtitle!="当前免费"));
    }
    #[test] fn engines_must_match_the_explicit_choice(){
        assert_eq!(engine_key(0),Ok("local"));assert!(engine_key(3).is_err());
        let v=json!({"translation":"ok","engine":"api","to":"en"});
        assert!(services::engine_result(&v,&json!("en"),"api").is_ok());
        assert!(services::engine_result(&v,&json!("en"),"cloud").is_err());
    }
    #[test] fn clipboard_never_guesses_registration(){
        let mut v=json!({"hotkeys":{"clip":"Alt+C"},"status":{"clip":true}});
        assert!(clip_key(&v).contains("未报告"));v["captured"]=json!(true);assert!(clip_key(&v).contains("已注册"));
    }
}
