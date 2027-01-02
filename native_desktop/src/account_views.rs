//! Native section bindings. Only render allow-listed public fields.
use super::{settings,services::{Listing,Row},MainWindow,Reply,Task,QueuedTask};
use serde_json::{Value,json};
use slint::{ComponentHandle,Model,ModelRc,SharedString};
use std::{path::PathBuf,sync::mpsc::Sender};

const EXTRA:&[(&str,&str,&str,&str)]=&[
];
pub fn installed_ids()->Option<Vec<String>>{
    let file=PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("XiaoyuToolbox/appearance.json");
    let data:Value=serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
    Some(data["modules"]["installed"].as_array()?.iter().filter_map(Value::as_str).map(str::to_owned).collect())
}
pub fn extra_entries()->Vec<(&'static str,&'static str)>{
    EXTRA.iter().map(|(id,name,_,_)|(*id,*name)).collect()
}
fn strings(slice:&[SharedString])->ModelRc<SharedString>{slice.into()}
pub fn register(u:&MainWindow,demo:bool){
    let ids=if demo{None}else{installed_ids()};
    let mut labels=u.get_nav_labels().iter().collect::<Vec<_>>();
    let mut marks=u.get_nav_marks().iter().collect::<Vec<_>>();
    let mut notes=u.get_page_notes().iter().collect::<Vec<_>>();
    for (id,name,mark,note) in EXTRA{
        let show=demo||ids.as_ref().map_or(false,|v|v.iter().any(|s|s==id));
        labels.push(if show{(*name).into()}else{SharedString::default()});
        marks.push((*mark).into());notes.push((*note).into());
    }
    while labels.len() < 22 {
        labels.push(SharedString::default());
        marks.push(SharedString::default());
        notes.push(SharedString::default());
    }
    let show_totem = demo || ids.as_ref().map_or(true, |v| v.iter().any(|s| s == "totem-glyph"));
    labels.push(if show_totem { "图片转矢量".into() } else { SharedString::default() });
    marks.push("ico:totem".into());
    notes.push("本地图片转 SVG 矢量图与风格化海报（5 种风格）".into());
    notes[13]="按来源查看用量或进入 Codex 账号管理".into();
    notes[14]="按来源查看用量或进入 Antigravity 账号管理".into();
    u.set_nav_labels(strings(&labels));u.set_nav_marks(strings(&marks));u.set_page_notes(strings(&notes));
    u.set_sections_enabled(true);
}
fn text(v:&Value)->String{match v{
    Value::String(s)=>s.chars().take(200).collect(),
    Value::Bool(b)=>if *b{"是"}else{"否"}.into(),
    Value::Number(n)=>n.to_string(),_=>String::new()
}}
fn field(v:&Value,keys:&[&str])->String{
    keys.iter().filter_map(|k|v.pointer(k)).map(text).find(|s|!s.trim().is_empty()).unwrap_or_default()
}
fn lines(v:&Value,pairs:&[(&str,&str)])->String{
    pairs.iter().filter_map(|(path,title)|{
        let s=text(v.pointer(path)?);
        (!s.is_empty()).then(||format!("{title}　{s}"))
    }).collect::<Vec<_>>().join("\n")
}
fn row(id:String,title:String,subtitle:String,tag:String,detail:String)->Row{
    Row{id,title,subtitle,tag,detail,rank:0,metrics:vec![],free_percent:None}
}
fn visible_id(id:&str)->bool{
    !id.is_empty()&&id.len()<=160&&!id.contains(['\\','/',':','?','#'])&&!id.chars().any(char::is_control)
}
fn endpoint(page:i32)->Result<&'static str,&'static str>{
    Ok(match page{
        13=>"/api/codex/status",14=>"/api/antigravity/status",
        _=>return Err("模块不可用")
    })
}
fn sample(page:i32)->Value {
    let first=json!({
        "id":"account-1","name":"工作主号","email":"work.main@demo.local",
        "is_active":true,"enabled":true,"site":"cn-cli","region":"cn","isActive":true,"in_pool":true,
        "routed":true,"info":{"plan_type":"Pro","email":"work.main@demo.local","exp_minutes":11220,"has_refresh":true},
        "quota":{"remaining":82,"primary":{"used_percent":18,"reset_after":"3h 40m"},"secondary":{"used_percent":35,"reset_after":"4d 12h"}}
    });
    let second=json!({
        "id":"account-2","name":"备用节点号","email":"backup.node@demo.local",
        "site":"global","region":"global","enabled":false,"isActive":false,"in_pool":false,"routed":false,
        "info":{"plan_type":"Plus","email":"backup.node@demo.local","exp_minutes":7320,"has_refresh":true},
        "quota":{"remaining":64,"primary":{"used_percent":36,"reset_after":"4h 50m"},"secondary":{"used_percent":20,"reset_after":"5d 02h"}}
    });
    let third=json!({
        "id":"account-3","name":"海外备用号","email":"oversea.dev@demo.local",
        "site":"global","region":"global","enabled":false,"isActive":false,"in_pool":false,"routed":false,
        "info":{"plan_type":"Team","email":"oversea.dev@demo.local","exp_minutes":4500,"has_refresh":false},
        "quota":{"remaining":45,"primary":{"used_percent":55,"reset_after":"1h 25m"},"secondary":{"used_percent":40,"reset_after":"6d 01h"}}
    });
    match page {
        13=>json!({
            "ok":true,"active_profile_id":"account-1",
            "current_active":{"id":"account-1","email":"work.main@demo.local","plan_type":"Pro","exp_minutes":11220,"has_refresh":true,"auto_refresh":true},
            "active_quota":{"primary_window":{"used_percent":18,"reset_after_seconds":13200},"secondary_window":{"used_percent":35,"reset_after_seconds":388800}},
            "profiles":[first,second,third]
        }),
        14=>json!({
            "ok":true,"active_profile_id":"account-1",
            "current_active":{"id":"account-1","email":"work.main@demo.local","plan":"Ultra","exp_minutes":9600,"has_refresh":true},
            "quota":[
                {"displayName":"Gemini Models (Flash / Pro)","buckets":[{"window":"5h","remainingFraction":0.86,"resetTime":"3h 15m"}]},
                {"displayName":"Claude / GPT-OSS","buckets":[{"window":"5h","remainingFraction":0.62,"resetTime":"2h 48m"}]}
            ],
            "profiles":[first,second,third]
        }),
        _=>json!({
            "ok":true,"running":true,"relay_alive":true,"cli_configured":true,"local_ready":true,"cc_adapter_enabled":true,
            "active_account_id":"account-1",
            "stats":{"today_req":96,"today_tokens":420000},
            "routes":["cc-main","cc-backup"],
            "routes_live":["cc-main"],
            "accounts":[first,second]
        })
    }
}
fn accounts(page:i32,v:&Value)->Result<Listing,&'static str>{
    if v["ok"]==false||v["status"]=="error"{return Err("账号服务未就绪");}
    let mut rows:Vec<Row>=vec![];
    let summary=lines(v,&[("/running","运行中"),("/relay_alive","中继"),("/cli_configured","CLI 已配置"),
        ("/qcode_running","客户端"),("/stats/today_req","今日请求"),("/usage/today_req","今日请求"),("/recommended_model","推荐模型")]);
    {
        let input=v[if page==13||page==14{"profiles"}else{"accounts"}].as_array().ok_or("服务未返回账号列表")?;
        let active=field(v,&["/active_profile_id","/active_account_id"]);
        for item in input{
            let id=text(&item["id"]);
            if !visible_id(&id)||rows.iter().any(|r|r.id==id){return Err("账号标识缺失或重复，禁止切换");}
            let name=field(item,&["/name","/label","/nickname","/display_name"]);
            let name=if name.is_empty(){format!("账号 {}",rows.len()+1)}else{name};
            let tag=
            if item["is_active"]==true||item["is_live_active"]==true||active==id{"本机使用"}else{"预设"};
            let sub=field(item,&["/site","/region","/provider","/info/plan_type","/updated_at"]);
            let details=lines(item,&[("/info/plan_type","套餐"),("/region","区域"),("/site","站点"),("/provider","提供方"),
                ("/pool_intent","分发意图"),("/in_pool","号池"),
                ("/enabled","已启用"),
                ("/display_exhausted","额度已耗尽"),("/exhausted","额度已耗尽"),("/failCount","失败次数"),
                ("/display_remaining","剩余额度"),("/pointsRemain","剩余额度"),("/quota/remaining","剩余额度"),
                ("/display_five_hour","5 小时已用"),("/display_requests","今日请求"),
                ("/quota/primary/used_percent","主窗口已用 %"),("/quota/secondary/used_percent","次窗口已用 %"),
                ("/quota/reset_at","重置时间"),("/credits","额度"),("/updated_at","最近更新"),("/lastUsedAt","最近使用")]);
            rows.push(row(id,name,sub,tag.into(),if details.is_empty(){"未返回更多公开字段".into()}else{details}));
        }
    }
    let note=format!("{} 项　{}",rows.len(),summary.replace('\n',"  ·  "));
    Ok(Listing{rows,note})
}

pub struct Selection{
    pub page:i32,action:String,target:String,sub:String,enabled:Option<bool>,argument:String,_variant:i32,
}
type Change=(&'static str,Value);
impl Selection{
    pub fn read(page:i32,variant:i32)->Self{
        Self{page,_variant:variant,action:String::new(),target:String::new(),argument:String::new(),sub:String::new(),enabled:None}
    }
    pub fn for_action(
        page: i32,
        variant: i32,
        action: String,
        target: String,
        sub: String,
        enabled: Option<bool>,
        argument: String,
    ) -> Self {
        Self { page, _variant: variant, action, target, sub, enabled, argument }
    }
    fn change(&self)->Result<Change,&'static str>{
        let id=self.target.as_str();
        let action=self.action.as_str();
        if !visible_id(id)&&!matches!(action,"save"|"quota"){return Err("请先选择账号");}
        Ok(match (self.page,action){
            (13,"switch")=>("/api/codex/switch",json!({"target":id})),
            (14,"switch")=>("/api/antigravity/switch",json!({"target":id,"restart":true})),
            (13|14,"save")=>{
                let name=self.argument.trim();
                if name.is_empty()||name.chars().count()>64{return Err("请填写 1–64 字的预设名");}
                (if self.page==13{"/api/codex/save_current"}else{"/api/antigravity/save_current"},json!({"name":name}))
            }
            (13|14,"delete")=>(if self.page==13{"/api/codex/profile/delete"}else{"/api/antigravity/profile/delete"},json!({"id":id})),
            _=>return Err("当前页面不支持该操作"),
        })
    }
    pub fn run(&self,demo:bool,port:u16)->Result<Reply,&'static str>{
        let http=settings::client(70);
        let read=|route:&str|->Result<Value,&'static str>{
            let (code,v)=settings::get_json(&http,port,route).map_err(|_|"未能连接本机后台")?;
            if code!=200||v["ok"]==false||v["status"]=="error"{return Err("服务未就绪或模块未安装");}
            Ok(v)
        };
        let data=|route:&str,body:&Value|->Result<Value,&'static str>{
            let (code,v)=settings::post_json(&http,port,route,body).map_err(|_|"未收到应答，请刷新核对后再操作")?;
            if code!=200||v["ok"]==false||v["status"]=="error"{return Err("操作未获确认，请刷新核实");}
            Ok(v)
        };
        let route=endpoint(self.page)?;
        let mut msg=if demo{"演示数据 · 不访问实际账号"}else{"已读取本机状态"};
        let mut quota_sample: Option<Value> = None;
        if !self.action.is_empty(){
            if self.action=="quota"&&matches!(self.page,13|14){
                if !visible_id(&self.target){return Err("请选择账号");}
                if !demo{
                    let endpoint=if self.page==13{"codex"}else{"antigravity"};
                    read(&format!("/api/{endpoint}/quota?force=1&id={}",super::services::enc(&self.target)))?;
                }
            }else{
                let (api,body)=self.change()?;
                if !demo{
                    let ack=data(api,&body)?;
                    if ack["ok"]!=true&&ack["status"]!="success"{return Err("操作状态未知，请手动刷新核实");}
                }
            }
            msg=if demo{"已模拟操作 · 未改变账号或分发状态"}else if quota_sample.is_some(){"已读取目标账号额度"}else{"已提交 · 以下为重新读取的状态"};
        }
        let mut snapshot = if demo {
            sample(self.page)
        }
        else {
            read(route)?
        };
        if !demo && self.page == 13 && (snapshot["active_quota"].is_null() || !snapshot["active_quota"]["primary_window"].is_object()) {
            if let Ok(cq) = read("/api/codex/quota") {
                if let Some(obj) = snapshot.as_object_mut() {
                    obj.insert("active_quota".into(), cq);
                }
            }
        }
        let mut listing=accounts(self.page,&snapshot)?;
        if !demo&&self.action=="switch"&&!listing.rows.iter().any(|r|r.id==self.target&&r.tag=="本机使用"){
            return Err("当前账号未与目标一致，请刷新核对");
        }
        if !demo&&self.action=="toggle"&&!listing.rows.iter().any(|r|r.id==self.target&&Some(r.tag=="已停用")==self.enabled&&r.tag!="状态未知"){
            return Err("账号启用状态未确认，请刷新核对");
        }
        listing.note=format!("{msg}　{}",listing.note);
        Ok(Reply::SectionFull(listing, snapshot))
    }
}

pub fn install(ui:&MainWindow,tx:&Sender<QueuedTask>){
    let weak=ui.as_weak();let queue=tx.clone();
    ui.on_section_action(move|action|{
        let Some(u)=weak.upgrade()else{return;};
        let page=u.get_page();
        if matches!(page,13|14) && (action=="usage"||action=="profiles") && !u.get_busy(){
            u.set_section_mode(action=="profiles");u.set_section_confirm(false);super::show_panel_rows(&u,ModelRc::default());u.invoke_refresh();return;
        }
        if !(matches!(page,13|14)&&u.get_section_mode()||(16..=20).contains(&page))||u.get_busy(){return;}
        if !u.get_section_confirm(){return;}
        let row=u.get_panel_rows().iter().find(|r|r.key==u.get_panel_key());
        let mut op=Selection::read(page,u.get_choice());
        op.action=action.to_string();
        op.argument=u.get_section_name().trim().into();
        if let Some(r)=row {
            if action=="delete"&&r.badge=="本机使用" {u.set_panel_status("不能删除当前账号".into());return;}
            op.target=r.key.to_string();op.sub=r.sub.to_string();
            op.enabled=match r.badge.as_str(){"已停用"=>Some(false),"已启用"=>Some(true),_=>None};
        }
        u.set_section_confirm(false);
        if queue.send((u.get_view_revision(),Task::Section(op))).is_ok(){u.set_busy(true);u.set_panel_status("正在提交并核对状态".into());}
    });
}
#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn refuses_missing_targets_and_unknown_operations(){
        let mut q=Selection::read(13,0);
        q.action="switch".into();assert!(q.change().is_err());
        q.target="acc-B".into();assert_eq!(q.change().unwrap().1,json!({"target":"acc-B"}));
    }
    #[test] fn private_account_data_never_enters_rows(){
        for page in [13,14,
        ]{
            let mut data=sample(page);
            let field=if page<=14{"profiles"}else if page==18{"models"}else{"accounts"};
            data[field][0]["credential"]="not-for-display".into();
            data[field][0]["phoneNumber"]="not-for-display".into();
            let view=accounts(page,&data).unwrap();
            assert!(!format!("{view:?}").contains("not-for-display"));
            assert!(!view.rows.is_empty());
        }
    }
}
