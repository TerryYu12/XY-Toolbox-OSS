//! Native commands for node diagnostics and disk cleanup. Only typed, allow-listed
//! fields leave the worker; configuration secrets and subscription URLs stay out.
use super::{settings,services::{self,Listing,Row},MainWindow,Reply,Task,QueuedTask};
use serde_json::{Value,json};
use slint::{ComponentHandle,Model,ModelRc};
use std::sync::mpsc::Sender;

pub struct Request {
    pub page:i32, action:String, argument:String, paths:Vec<String>, node:String,
    thresholds:[String;3],
}
pub enum View {
    List(&'static str,Listing),
    Wait(String,String),
    Message(String),
    Preview(String,bool),
    Reload,
}
fn string(v:&Value)->String{
    match v{
        Value::String(s) if !s.is_empty()=>s.chars().take(500).collect(),
        Value::Number(n)=>n.to_string(),Value::Bool(true)=>"是".into(),Value::Bool(false)=>"否".into(),
        Value::Array(a)=>a.iter().filter(|v|v.is_string()).take(18).map(string).collect::<Vec<_>>().join(" / "),
        _=>"—".into()
    }
}
fn details(v:&Value,fields:&[(&str,&str)])->String{
    fields.iter().filter_map(|(key,name)|{
        let item=v.pointer(key)?;
        if item.is_null()||item==""||item.is_object(){return None;}
        Some(format!("{name}　{}",string(item)))
    }).collect::<Vec<_>>().join("\n")
}
fn row(id:String,title:String,subtitle:String,tag:String,detail:String)->Row{
    Row{id,title,subtitle,tag,detail,rank:0,metrics:vec![],free_percent:None}
}
fn list(kind:&'static str,rows:Vec<Row>,note:String)->View{View::List(kind,Listing{rows,note})}
fn array(v:&Value)->Result<&[Value],&'static str>{v.as_array().map(Vec::as_slice).ok_or("服务缺少列表，已保留原数据")}
fn node_profile(v:&Value)->String{
    details(v,&[("/status","状态"),("/ip","IP"),("/country","国家"),("/city","城市"),("/asn","ASN"),("/org","机构"),
        ("/fraud_score","风险分"),("/is_residential","住宅"),("/is_native","原生"),("/is_broadcast","广播"),
        ("/ippure/risk_score","IPPure"),("/ipinfo/org","IPinfo"),("/ipwho/country","IPWho"),
        ("/scamalytics/score","Scamalytics"),("/ipqualityscore/fraud_score","IPQS"),("/ping0/score","Ping0"),
        ("/ping0/usecount","共享人数"),("/ipapi_is/is_datacenter","数据中心"),("/ipapi_is/is_vpn","VPN"),
        ("/quality_judge/proxy_mode/summary","代理评估"),("/quality_judge/residential_mode/summary","住宅评估"),("/rdns/hostname","反向 DNS")])
}
fn thresholds(values:&[String;3])->Result<Value,&'static str>{
    let read=|s:&str|s.trim().parse::<u8>().ok().filter(|v|*v<=100).ok_or("风险阈值应为 0 到 100 的整数");
    let good=read(&values[0])?;let bad=read(&values[1])?;let lanes=read(&values[2])?;
    if good>bad||!(1..=8).contains(&lanes){return Err("合格阈值不能高于不合格阈值，并发限 1 到 8");}
    Ok(json!({"ok_threshold":good,"bad_threshold":bad,"concurrency":lanes}))
}
fn candidates(data:&Value)->Result<View,&'static str>{
    let mut rows=vec![];
    for item in array(&data["candidates"])?{
        let path=item["path"].as_str().filter(|s|!s.is_empty()).ok_or("候选缺少完整路径")?;
        let name=std::path::Path::new(path).file_name().and_then(|v|v.to_str()).unwrap_or(path);
        let risk=match item["risk"].as_str(){Some("safe")=>"安全",Some("caution")=>"谨慎",_=>"需确认"};
        let d=details(item,&[("/title","规则"),("/category_name","类别"),("/owner_app","归属"),("/purpose","用途"),
            ("/advice","建议"),("/recreate_cost","重建成本"),("/project_warning","工程提醒"),("/mtime_h","修改时间")]);
        rows.push(row(path.into(),name.into(),format!("{risk} · {}",string(&item["title"])),string(&item["size_h"]),format!("{path}\n\n{d}")));
    }
    let note=format!("{} 个候选 · {}　{}{}",rows.len(),string(&data["summary"]["total_size_h"]),
        if data["limited"]==true{"达到扫描上限，结果不完整"}else{"默认未选择"},
        data["skipped"].as_u64().filter(|n|*n>0).map(|n|format!(" · 跳过 {n} 项")).unwrap_or_default());
    Ok(list("candidates",rows,note))
}
fn example(page:i32,action:&str)->Value{
    match (page,action){
        (8,"result")=>json!({"summary":{"total_size_h":"18.0MB"},"candidates":[
            {"path":"D:\\Example\\Temp\\old.tmp","title":"超过 7 天的临时文件","risk":"safe","size_h":"12.0MB","advice":"核对路径后可回收"},
            {"path":"D:\\Example\\build.pyc","title":"Python 编译缓存","risk":"review","size_h":"6.0MB","advice":"可重新生成"}]}),
        (8,"rules")=>json!({"rules":[{"title":"用户临时文件","id":"user-temp","pattern":"{users}/*/appdata/local/temp/**","risk":"safe","category_name":"系统缓存"}]}),
        (8,"protected_paths")=>json!({"paths":["D:\\Example\\Keep"]}),
        (8,"report")=>json!({"dry_run":true,"total_freed_h":"12.0MB","total_skipped":0,"results":[{"path":"D:\\Example\\Temp\\old.tmp","action":"dry_run","note":"仅预览"}]}),
        (15,"env")=>json!({"env":{"collections":{"subscriptions":[{"name":"示例订阅","usable":2,"raw":3,"skipped":1}]}}}),
        (15,"health")=>json!({"items":[{"name":"示例订阅","yaml_ok":true,"unique_count":2,"duplicate_count":1}]}),
        (15,"current")=>json!({"proxy_egress":{"ip":"192.0.2.1","country":"示例地区","fraud_score":18},"direct_egress":{"ip":"198.51.100.1","status":"示例"}}),
        (15,"ip")=>json!({"ip":"192.0.2.1","ippure":{"risk_score":18},"ping0":{"usecount":"1 - 10"}}),
        (15,"trace")=>json!({"target":"example.org","outbound_chain":["演示策略","示例出口"]}),
        (15,"dns")=>json!({"leak_detected":false,"fake_ip_mode":{"enabled":true}}),
        (15,"series")=>json!({"series":[{"scanned_at":"2026-12-24","classification":"合格","fraud_score":19}]}),
        _=>json!({"ok":true,"started":true,"running":false,"scanning":false,"cleaning":{"running":false},"has_result":true})
    }
}

impl Request {
    pub fn run(self,port:u16,demo:bool)->Result<Reply,&'static str>{
        let http=settings::client(55);
        let a=self.action.as_str();
        let arg=self.argument.trim();
        let request=|api:&str,body:Option<Value>|->Result<Value,&'static str>{
            if demo{return Ok(example(self.page,api.split('?').next().unwrap().rsplit('/').next().unwrap()));}
            let (code,v)=if let Some(body)=body{settings::post_json(&http,port,api,&body)}else{settings::get_json(&http,port,api)}
                .map_err(|_|"本机服务未连接、响应过大或请求超时，请刷新核实")?;
            if code==404{return Err("接口未启用，请检查模块安装状态与上游服务");}
            if code==409{return Err("任务冲突或预览已失效，请重新检查");}
            if code!=200||v["ok"]==false||!v.is_object(){return Err("后台未确认操作，请检查输入、权限或服务状态");}
            Ok(v)
        };
        let disk=|route:&str,body:Option<Value>|request(&format!("/api/cleaner/{route}"),body);
        let nodes=|route:&str,body:Option<Value>|request(&format!("/api/clashnodes/{route}"),body);
        let inspect=|route:&str|request(&format!("/api/clash/inspector/{route}"),None);
        let out=match (self.page,a) {
            (8,"quick"|"deep")=>{
                let roots=arg.split(';').map(str::trim).filter(|s|!s.is_empty()).collect::<Vec<_>>();
                if roots.is_empty(){return Err("请选择盘符或输入绝对目录");}
                let v=disk("scan",Some(json!({"roots":roots,"deep":a=="deep"})))?;
                if v["ok"]!=true{return Err("扫描未启动");}
                View::Wait("scan-status".into(),"扫描中".into())
            }
            (8,"scan-status"|"clean-status"|"preview-status")=>{
                let v=disk("status",None)?;
                if v["error"].as_str().is_some_and(|s|!s.is_empty()){return Err("扫描失败，请检查目录权限");}
                if v["scanning"]==true||v["cleaning"]["running"]==true{
                    let note=if v["scanning"]==true{format!("扫描中 · {}",string(&v["scan_progress"]))}
                        else{format!("逐项复核中  {} / {}",string(&v["cleaning"]["done"]),string(&v["cleaning"]["total"]))};
                    View::Wait(a.into(),note)
                }else if a=="scan-status"{candidates(&disk("result",None)?)?}
                else{
                    let rep=disk("report",None)?;
                    if rep["dry_run"]!=(a=="preview-status")&&!demo{return Err("未取得本次操作报告，请重新检查");}
                    let valid=rep["total_skipped"]==0 && (rep["total_failed"]==0||demo)
                        && (demo||rep["results"].as_array().is_some_and(|rows|crate::tools_redesign::preview_matches_paths(&self.paths, rows.iter().map(|row| row["path"].as_str()))));
                    if a=="preview-status"{
                        View::Preview(format!("预览 · {} 项 · {} · 跳过 {} 项　{}",self.paths.len(),string(&rep["total_freed_h"]),string(&rep["total_skipped"]),if valid{"请核对所选路径"}else{"请重新扫描"}),valid)
                    }else{report(&rep)?}
                }
            }
            (8,"result")=>candidates(&disk("result",None)?)?,
            (8,"preview"|"recycle")=>{
                if self.paths.is_empty(){return Err("未选择候选");}
                let ack=disk("clean",Some(json!({"paths":self.paths,"dry_run":a=="preview","confirm":a=="recycle"})))?;
                if demo && a=="recycle"{return Ok(Reply::Utility(View::Message("演示模式未移动任何文件".into())));}
                if !demo && (ack["submitted"].as_u64()!=Some(self.paths.len() as u64)||ack["dry_run"]!=(a=="preview")){return Err("提交范围未确认，请查看报告");}
                View::Wait(if a=="preview"{"preview-status"}else{"clean-status"}.into(),"正在复核候选".into())
            }
            (8,"report")=>report(&disk("report",None)?)?,
            (8,"protect"|"unprotect"|"protected")=>{
                if a!="protected"{
                    if arg.is_empty(){return Err("未指定路径");}
                    if disk("protect_path",Some(json!({"path":arg,"action":if a=="protect"{"add"}else{"remove"}})))?["ok"]!=true{return Err("保护列表未更新");}
                }
                let v=disk("protected_paths",None)?;
                let rows=array(&v["paths"])?.iter().filter_map(Value::as_str).map(|p|row(p.into(),p.into(),"持久保护".into(),"已保护".into(),p.into())).collect();
                list("protected",rows,"受保护的路径及其子项不会参与清理".into())
            }
            (8,"rules")=>{
                let data=disk("rules",None)?;
                let rows=array(&data["rules"])?.iter().map(|v|row(string(&v["id"]),string(&v["title"]),string(&v["category_name"]),string(&v["risk_name"]),
                    details(v,&[("/pattern","路径规则"),("/description","说明"),("/needs_admin","需要管理员")]))).collect();
                list("rules",rows,format!("{} 条内置规则",string(&data["count"])))
            }
            (8,"top")=>{
                let data=disk("result",None)?;
                let rows=array(&data["top_dirs"])?.iter().map(|v|row(string(&v[1]),string(&v[1]),"目录空间".into(),string(&v[0]),string(&v[1]))).collect();
                list("top",rows,"本轮扫描 · 目录占用排行".into())
            }
            (15,"start"|"stop"|"reset"|"retest")=>{
                let mut body=json!({"action":a});
                if a=="start"&&!arg.is_empty(){body["subscriptions"]=json!(arg.split(';').map(str::trim).filter(|s|!s.is_empty()).collect::<Vec<_>>());}
                if a=="retest"{
                    if self.node.is_empty(){return Err("请先从检测结果中选择节点");}
                    body["node"]=json!(self.node);
                }
                let v=nodes("start",Some(body))?;
                if v["ok"]!=true{return Err("操作未确认");}
                if a=="start"||a=="stop"{View::Wait("status".into(),if a=="stop"{"正在停止巡检"}else if v["started"]==false{"已有巡检在运行"}else{"巡检任务已提交"}.into())}
                else{View::Reload}
            }
            (15,"status")=>{
                let v=nodes("status",None)?;
                if v["error"].as_str().is_some_and(|e|!e.is_empty()){return Err("上轮巡检报错，请检查订阅和隔离内核状态");}
                if v["running"]==true{
                    View::Wait("status".into(),format!("{} · {} / {}　{}",string(&v["phase"]),string(&v["progress"]["done"]),string(&v["progress"]["total"]),string(&v["progress"]["current_display"])))
                }else{View::Reload}
            }
            (15,"current")=>{
                let v=inspect("current?force=1")?;
                let rows=[("proxy_egress","代理出口"),("direct_egress","直连出口")].into_iter()
                    .map(|(key,name)|row(key.into(),name.into(),string(&v[key]["country"]),string(&v[key]["status"]),node_profile(&v[key]))).collect();
                list("diagnostic",rows,format!("出口检测 · {}",string(&v["timestamp"])))
            }
            (15,"trace"|"dns"|"ip"|"cf"|"direct-cf"|"neighbors")=>{
                let (title,detail)=match a {
                    "trace"=>{
                        let host=arg.trim_end_matches('.');
                        if host.is_empty()||host.len()>253||!host.split('.').all(|s|!s.is_empty()&&s.len()<=63&&s.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-')){return Err("请输入域名，例如 example.org");}
                        let v=inspect(&format!("trace?domain={}",services::enc(host)))?;
                        ("链路诊断",details(&v,&[("/target","目标"),("/dns_resolution/status","解析"),("/dns_resolution/answers","地址"),("/rule_match/type","规则类型"),("/rule_match/payload","匹配项"),("/rule_match/target_proxy","策略"),("/outbound_chain","链路"),("/estimated_egress/desc","出口")]))
                    }
                    "ip"=>{
                        let ip=arg.parse::<std::net::IpAddr>().map_err(|_|"请输入合法 IPv4 或 IPv6 地址")?;
                        ("单 IP 画像",node_profile(&inspect(&format!("ip?ip={}",services::enc(&ip.to_string())))?))
                    }
                    "dns"=>("DNS 诊断",details(&inspect("dns")?,&[("/leak_detected","检测到泄漏"),("/upstream_resolver/ip","上游"),("/upstream_resolver/geo","地区"),("/fake_ip_mode/enabled","Fake-IP")])),
                    "neighbors"=>("共享出口",details(&inspect("neighbors")?,&[("/count_users","用户数"),("/count_messages","留言数"),("/ping0_usecount","Ping0 共享人数")])),
                    _=>{
                        let v=inspect(if a=="cf"{"cfscore?side=proxy&force=1"}else{"cfscore?side=direct&force=1"})?;
                        ("Cloudflare 评分",details(&v,&[("/score","评分"),("/loc","地区"),("/flags/open_proxy","开放代理"),("/flags/residential","住宅"),("/flags/corporate","企业")]))
                    }
                };
                if detail.is_empty(){return Err("诊断来源未返回可展示的字段");}
                list("diagnostic",vec![row(a.into(),title.into(),arg.into(),"".into(),detail)],title.into())
            }
            (15,"env"|"health"|"online")=>{
                let v=nodes(if a=="online"{"health?online=1"}else{a},None)?;
                let rows=array(if a=="env"{&v["env"]["collections"]["subscriptions"]}else{&v["items"]})?.iter().map(|r|{
                    let name=string(&r["name"]);
                    row(name.clone(),name,string(&r["kind"]),if a=="env"{format!("可用 {}",string(&r["usable"]))}else{format!("YAML {}",string(&r["yaml_ok"]))},
                        details(r,&[("/raw","原始"),("/usable","可用"),("/skipped","跳过"),("/unique_count","去重后"),("/duplicate_count","重复"),("/expire_at","到期时间"),("/traffic_total_gb","总流量 GB")]))
                }).collect();
                list("subscriptions",rows,"订阅概览 · 仅显示名称和统计".into())
            }
            (15,"series")=>{
                if self.node.is_empty(){return Err("请先选择节点");}
                let v=if demo{example(15,"series")}else{nodes(&format!("history?node={}",services::enc(&self.node)),None)?};
                let rows=array(&v["series"])?.iter().enumerate().rev().map(|(i,r)|row(i.to_string(),string(&r["scanned_at"]),string(&r["country_code"]),string(&r["classification"]),details(r,&[("/checked_at","检测时间"),("/fraud_score","风险分"),("/dual_green","双绿"),("/ip_redacted","脱敏出口")]))).collect();
                list("series",rows,"单节点历史 · 按指纹匹配".into())
            }
            (15,"config")=>{
                let v=nodes("config",Some(thresholds(&self.thresholds)?))?;
                if v["ok"]!=true{return Err("参数未保存");}View::Message("已保存阈值和并发设置".into())
            }
            _=>return Err("页面操作不匹配")
        };
        Ok(Reply::Utility(out))
    }
}

fn report(v:&Value)->Result<View,&'static str>{
    let rows=array(&v["results"])?.iter().enumerate().map(|(i,r)|{
        row(i.to_string(),string(&r["path"]),string(&r["action"]),"".into(),details(r,&[("/path","路径"),("/note","结果"),("/size","字节")]))
    }).collect();
    Ok(list("report",rows,format!("{} · 逻辑量 {} · 跳过 {} 项",if v["dry_run"]==true{"预览报告"}else{"回收站报告"},string(&v["total_freed_h"]),string(&v["total_skipped"]))))
}

fn page_rows(ui:&MainWindow){
    let all=ui.get_utility_rows();
    let page=ui.get_tool_index().max(0) as usize;
    let rows=super::model(all.iter().skip(page*60).take(60).collect());
    super::show_panel_rows(ui,rows);
    let n=all.iter().filter(|r|r.active).count();
    ui.set_tool_selected(n as i32);
}
pub fn reset(ui:&MainWindow){
    ui.set_tool_pending(Default::default());ui.set_tool_kind(Default::default());
    ui.set_tool_confirm(false);ui.set_tool_preview(false);ui.set_tool_selected(0);
    ui.set_utility_rows(ModelRc::default());ui.set_tool_index(0);
}
pub fn apply(ui:&MainWindow,v:View){
    ui.set_tool_pending(Default::default());
    ui.set_tool_confirm(false);
    match v{
        View::List(kind,listing)=>{
            reset(ui);
            let (rows,note)=super::listing_to_entries(listing);
            ui.set_tool_kind(kind.into());ui.set_utility_rows(rows);page_rows(ui);
            ui.set_panel_status(note.into());
        }
        View::Wait(next,msg)=>{ui.set_tool_pending(next.into());ui.set_panel_status(msg.into());}
        View::Message(msg)=>ui.set_panel_status(msg.into()),
        View::Preview(msg,valid)=>{ui.set_panel_status(msg.into());ui.set_tool_preview(valid);}
        View::Reload=>ui.invoke_refresh(),
    }
}
pub fn install(ui:&MainWindow,tx:&Sender<QueuedTask>){
    let queue=tx.clone();let weak=ui.as_weak();
    ui.on_utility(move|action,argument|{
        let Some(u)=weak.upgrade()else{return;};
        if u.get_busy()||!matches!(u.get_page(),8|15){return;}
        let a=action.as_str();
        if !u.get_tool_pending().is_empty() && u.get_tool_pending()!=action && a!="stop"{return;}
        if a=="prev"||a=="next"{
            let i=u.get_tool_index()+if a=="next"{1}else{-1};
            if i>=0 && (i as usize)*60<u.get_utility_rows().row_count(){u.set_tool_index(i);page_rows(&u);}
            return;
        }
        let candidate=u.get_tool_kind()=="candidates";
        if matches!(a,"pick"|"safe"|"clear"){
            if !candidate{return;}
            let mut rows=u.get_utility_rows().iter().collect::<Vec<_>>();
            for r in &mut rows{
                match a{
                    "pick" if r.key==argument=>r.active=!r.active,
                    "safe"=>r.active=r.sub.starts_with("安全 ·"),
                    "clear"=>r.active=false,
                    _=>{}
                }
            }
            u.set_tool_preview(false);u.set_tool_confirm(false);
            u.set_utility_rows(super::model(rows));page_rows(&u);
            u.set_panel_status(format!("已选择 {} 项，执行前须预览",u.get_tool_selected()).into());
            return;
        }
        if matches!(a,"recycle"|"reset"|"unprotect")&&!u.get_tool_confirm(){return;}
        if a=="unprotect" && (u.get_tool_kind()!="protected"||argument!=u.get_panel_key()){return;}
        if a=="recycle" && !u.get_tool_preview(){return;}
        if matches!(a,"preview"|"recycle") && !candidate{return;}
        let paths=u.get_utility_rows().iter().filter(|r|r.active).map(|r|r.key.to_string()).collect::<Vec<_>>();
        let node=if u.get_page()==15&&u.get_choice()!=8&&u.get_tool_kind().is_empty()&&u.get_panel_rows().iter().any(|e|e.key==u.get_panel_key()){
            u.get_panel_key().to_string()
        }else{String::new()};
        let req=Request{page:u.get_page(),action:action.to_string(),argument:argument.to_string(),paths,node,
            thresholds:[u.get_node_good().to_string(),u.get_node_bad().to_string(),u.get_node_lanes().to_string()]};
        u.set_tool_confirm(false);u.set_tool_preview(false);
        if queue.send((u.get_view_revision(),Task::Utility(req))).is_ok(){
            u.set_busy(true);u.set_panel_status("正在读取任务状态".into());
        }
    });
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn limits_do_not_accept_inverted_thresholds(){
        assert!(thresholds(&["31","30","1"].map(String::from)).is_err());
        assert!(thresholds(&["10","70","9"].map(String::from)).is_err());
        assert_eq!(thresholds(&["10","70","3"].map(String::from)).unwrap()["concurrency"],3);
    }
    #[test] fn diagnostics_never_render_unknown_fields(){
        let p=node_profile(&json!({"private":"excluded","ipapi":{"secret":"excluded"},"fraud_score":0}));
        assert!(p.contains('0'));assert!(!p.contains("excluded"));
    }
    #[test] fn only_explicit_safe_records_are_eligible(){
        let v=json!({"candidates":[{"title":"cache","path":"D:\\example","selected":true}]});
        let View::List(_,l)=candidates(&v).unwrap() else{panic!()};
        assert!(l.rows[0].subtitle.starts_with("需确认"));
        assert!(candidates(&json!({"candidates":[{"title":"missing path"}]})).is_err());
    }
}
