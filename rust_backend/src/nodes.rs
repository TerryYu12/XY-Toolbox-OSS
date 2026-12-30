//! History snapshots and the public projection of Clash audit results.
//! Only the existing isolated probe service writes the inventory and audit cache.
use serde_json::{json, Value};
use std::{fs, path::{Path, PathBuf}, time::Duration};

const PUBLIC: &str = "probe_name display_name node_names sources expected_country checked_at ip_redacted ip_family country country_code fraud_score is_residential is_broadcast is_native ippure_status ippure_error label_mismatch cf_score cf_country_codes cf_status cf_error fingerprint source_used delay_ms delay_error ipapi_status ipapi_error ipapi_asn ipapi_isp ipapi_proxy ipapi_hosting ping0_status ping0_error ping0_asn ping0_org ping0_location";
fn projection(row: &Value, keys: &str) -> Value {
    Value::Object(keys.split_ascii_whitespace().map(|k|(k.into(),row[k].clone())).collect())
}
fn read(p:&Path)->Option<Value>{
    if fs::symlink_metadata(p).ok()?.len()>32*1024*1024{return None;}
    serde_json::from_slice(&fs::read(p).ok()?).ok()
}
fn load(dir:&Path)->Vec<Value>{
    let mut rows=serde_json::Map::new();
    if let Some(Value::Object(data))=read(&dir.join("clash_node_audit_cache.json")){
        for (id,r) in data {
            if r.is_object(){rows.insert(r["fingerprint"].as_str().filter(|s|!s.is_empty()).unwrap_or(&id).into(),r);}
        }
    }
    rows.into_iter().map(|(_,v)|v).collect()
}
fn text(v:&Value)->&str{v.as_str().unwrap_or_default()}
fn ippure(v:&Value)->bool{text(&v["ippure_status"]).starts_with("ok")}
fn classify(v:&Value, cfg:&Value)->&'static str {
    let country=!text(&v["country_code"]).is_empty();
    let mismatch=v["label_mismatch"]==true;
    if !ippure(v){
        return if !country {"查询失败"}else if mismatch {"不合格"}else{"观察"};
    }
    let score=v["fraud_score"].as_f64();
    if mismatch || v["is_broadcast"]==true || score.is_some_and(|s|s>cfg["bad_threshold"].as_f64().unwrap_or(60.)){
        "不合格"
    }else if country && v["is_broadcast"]==false && score.is_some_and(|s|s<=cfg["ok_threshold"].as_f64().unwrap_or(30.)){
        "合格"
    }else{"观察"}
}
fn inc(n:&mut Value){*n=(n.as_u64().unwrap_or_default()+1).into();}
fn results(rows:Vec<Value>, cfg:&Value, filter:&str, search:&str, live:bool)->Value{
    let mut counts=json!({"ippure_ok":0,"ippure_error":0,"cf_ok":0,"cf_error":0,"delay_ok":0,"dual_green":0,"four_green":0,"mismatch":0,
        "classification":{"合格":0,"观察":0,"不合格":0,"查询失败":0}});
    let mut items=Vec::new();
    let query=search.trim().to_lowercase();
    for r in rows {
        let class=if live{match text(&r["classification"]) {v @ ("合格"|"观察"|"不合格"|"查询失败")=>v,_=>classify(&r,cfg)}}else{classify(&r,cfg)};
        let dual=r["is_residential"]==true&&r["is_native"]==true;
        let quad=if live {r["four_green"]==true && dual}else{dual
            && r["fraud_score"].as_f64().is_some_and(|s|s<cfg["dual_green_threshold"].as_f64().unwrap_or(40.))
            && r["cf_score"].as_f64().is_some_and(|s|s<cfg["cf_threshold"].as_f64().unwrap_or(40.))};
        inc(&mut counts["classification"][class]);
        inc(&mut counts[if ippure(&r){"ippure_ok"}else{"ippure_error"}]);
        match text(&r["cf_status"]) {
            "ok"=>inc(&mut counts["cf_ok"]),
            ""|"pending"=>{},
            s if !s.starts_with("not_needed")=>inc(&mut counts["cf_error"]),
            _=>{}
        }
        if r["delay_ms"].is_i64(){inc(&mut counts["delay_ok"]);}
        if dual{inc(&mut counts["dual_green"]);}
        if quad{inc(&mut counts["four_green"]);}
        if r["label_mismatch"]==true{inc(&mut counts["mismatch"]);}
        let matches=match filter {
            "ok"=>class=="合格","watch"=>class=="观察","bad"=>class=="不合格","fail"=>class=="查询失败",
            "dual"=>dual,"quad"=>quad,"mismatch"=>r["label_mismatch"]==true,_=>true
        };
        if !matches{continue;}
        if !query.is_empty(){
            let sources=r["sources"].as_array().into_iter().flatten().map(text).collect::<Vec<_>>().join(" ");
            let hay=[text(&r["display_name"]),&sources,text(&r["country"]),text(&r["country_code"])].join(" ").to_lowercase();
            if !hay.contains(&query){continue;}
        }
        let mut out=projection(&r,PUBLIC);
        out["classification"]=class.into();out["dual_green"]=dual.into();out["four_green"]=quad.into();
        items.push(out);
    }
    json!({"total":items.len(),"items":items,"counts":counts})
}

pub struct Audit {pub dir:PathBuf, pub upstream:u16}
impl Audit {
    pub fn list(&self, filter:&str, search:&str)->Value{
        // A running scan may not yet have persisted the latest batch.
        if let Some(mut live)=crate::http::fetch(self.upstream,"/api/clashnodes/results",Duration::from_secs(2)){
            if let Some(rows)=live["items"].as_array_mut(){
                return results(std::mem::take(rows),&Value::Null,filter,search,true);
            }
        }
        let cfg=read(&self.dir.join("clash_node_check.json")).unwrap_or_default();
        results(load(&self.dir),&cfg,filter,search,false)
    }
    pub fn history(&self,node:&str,limit:&str)->(u16,Value){
        let by_node=!node.is_empty();
        let limit=if by_node {60}else if let Ok(n)=limit.trim().parse::<i64>(){n.clamp(1,200) as usize}
            else{return (400,json!({"error":"limit 必须是整数"}))};
        let node=node.trim();
        if by_node&&node.is_empty(){return (400,json!({"error":"node 必填（probe 编号 / 显示名 / 节点名 / 指纹）"}));}
        let mut fp=None;
        let mut display=node.to_owned();
        if by_node {
            if node.len()==64&&node.bytes().all(|b|b.is_ascii_hexdigit()&&!b.is_ascii_uppercase()){fp=Some(node.to_owned());}
            else if let Some(r)=load(&self.dir).into_iter().find(|r|r["probe_name"]==node||r["display_name"]==node||r["node_names"].as_array().is_some_and(|names|names.iter().any(|n|n==node))){
                fp=r["fingerprint"].as_str().map(String::from);
                display=r["display_name"].as_str().unwrap_or(node).into();
            }
        }
        let mut files=fs::read_dir(self.dir.join("clash_node_history")).into_iter().flatten().flatten()
            .filter(|e|e.file_type().is_ok_and(|f|f.is_file()))
            .map(|e|e.path()).filter(|p|p.file_name().and_then(|s|s.to_str()).is_some_and(|n|n.starts_with("scan-")&&n.ends_with(".json"))).collect::<Vec<_>>();
        files.sort();
        let mut rows=vec![];
        for p in files.iter().skip(files.len().saturating_sub(limit)){
            let Some(data)=read(p).filter(Value::is_object) else {continue};
            if by_node{
                if let Some(r)=data["nodes"].as_array().into_iter().flatten().find(|v|fp.as_ref().map_or(v["display_name"]==node,|f|v["fingerprint"]==f.as_str())){
                    let mut row=projection(r,"checked_at classification fraud_score country_code ip_redacted dual_green");
                    row["scanned_at"]=data["scanned_at"].clone();rows.push(row);
                }
            }else{
                let mut row=projection(&data,"scanned_at trigger node_count counts");
                if !row["counts"].is_object(){row["counts"]=json!({});}
                row["file"]=p.file_name().unwrap().to_string_lossy().into_owned().into();rows.push(row);
            }
        }
        (200,if by_node {json!({"node":{"display_name":display,"fingerprint":fp},"series":rows})}else{json!({"kept_rounds":rows.len(),"rounds":rows})})
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test] fn thresholds_are_strict_and_missing_scores_stay_unknown(){
        let mut row=json!({"ippure_status":"ok_cached","country_code":"JP","is_broadcast":false});
        for (score,expected) in [(json!(30),"合格"),(json!(60),"观察"),(json!(61),"不合格"),(Value::Null,"观察"),(json!(false),"观察")]{
            row["fraud_score"]=score;assert_eq!(classify(&row,&Value::Null),expected);
        }
        row["label_mismatch"]=true.into();assert_eq!(classify(&row,&Value::Null),"不合格");
        assert_eq!(classify(&json!({}),&Value::Null),"查询失败");
    }
    #[test] fn filters_preserve_global_counts_and_never_forward_secrets(){
        let rows=vec![json!({"display_name":"Demo","server":"excluded","is_native":true,"is_residential":true,"cf_score":39,"fraud_score":39}),json!({})];
        let v=results(rows,&Value::Null,"quad","dem",false);
        assert_eq!(v["total"],1);assert_eq!(v["counts"]["classification"]["查询失败"],2);
        assert!(!v.to_string().contains("excluded"));
    }
}
