use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Page { Briefings, News, Rankings, Compare, Epic, Clipboard, Drives, Settings, Hotkeys, ModuleState, Translate, Models, Heatmap, OpenAi, Antigravity, Nodes, NodeHistory }

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub tag: String,
    pub rank: i32,
    pub metrics: Vec<Metric>,
    pub free_percent: Option<i32>,
    pub detail: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Metric {
    pub key: String, pub label: String, pub unit: String, pub value: String,
    // +1 means higher is better; -1 means lower; 0 is display only.
    pub preference: i32, pub order: usize,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Listing { pub rows: Vec<Row>, pub note: String }

pub fn free_percent(available: Option<u64>, total: Option<u64>) -> Option<i32> {
    let (free,total)=(available?,total?);
    if total==0 || free>total {return None;}
    Some(((free as u128 * 100) / total as u128) as i32)
}
fn cropped(s: &str, n: usize) -> String {
    let mut chars = s.chars();
    let mut out: String = chars.by_ref().take(n).collect();
    if chars.next().is_some() { out.push('…'); }
    out
}
fn value(v: &Value, keys: &[&str]) -> String {
    keys.iter().find_map(|k| match &v[*k] {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }).unwrap_or_default()
}
fn rows(v: &Value) -> Result<&[Value], &'static str> {
    v.as_array().map(Vec::as_slice).ok_or("接口缺少列表，保留上次数据")
}
fn as_text(v: &Value) -> Option<String> {
    match v { Value::String(s) if !s.trim().is_empty() => Some(s.clone()), Value::Number(n) => Some(n.to_string()), _ => None }
}
fn metadata(s: String, fallback: &str) -> String { if s.is_empty() { fallback.into() } else { s } }
pub fn enc(s: &str) -> String {
    let mut result = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { result.push(b as char); }
        else { use std::fmt::Write; write!(result, "%{b:02X}").expect("String formatting"); }
    }
    result
}
pub fn rank_key(choice:i32)->&'static str {
    ["aa_index","arena","livebench","multimodal__vision","arena__text__coding","arena__text__math","arena__text__creative_writing","multimodal__document","vals__index"].get(choice as usize).copied().unwrap_or("aa_index")
}
fn compare_key(choice:i32)->(&'static str,&'static str) {
    [("aa","text"),("arena","text"),("livebench","text"),("vals","text"),("arena","vision"),("arena","document")]
        .get(choice as usize).copied().unwrap_or(("aa","text"))
}
pub fn news_category(choice:i32)->&'static str {
    ["all","models","dev","research","industry"].get(choice as usize).copied().unwrap_or("all")
}
fn heatmap_days(choice:i32)->u64 {[7,30,90,180,365].get(choice as usize).copied().unwrap_or(7)}
// Read only the server's local ISO timestamp; do not relabel an unknown clock or convert its offset.
fn snapshot_stamp(s:&str)->Option<(&str,&str)> {
    let b=s.as_bytes();
    if b.len()!=25 || !b.is_ascii() || b[4]!=b'-' || b[7]!=b'-' || b[10]!=b'T'
        || b[13]!=b':' || b[16]!=b':' || !matches!(b[19],b'+'|b'-') || b[22]!=b':' {return None;}
    let number=|a,b|s[a..b].parse::<u16>().ok().filter(|_|s.as_bytes()[a..b].iter().all(u8::is_ascii_digit));
    let (year,month,day)=(number(0,4)?,number(5,7)?,number(8,10)?);
    let days=match month {1|3|5|7|8|10|12=>31,4|6|9|11=>30,
        2 if year%4==0&&(year%100!=0||year%400==0)=>29,2=>28,_=>return None};
    if year==0 || !(1..=days).contains(&day) || number(11,13)?>23 || number(14,16)?>59
        || number(17,19)?>59 || number(20,22)?>23 || number(23,25)?>59 {return None;}
    Some((&s[..10],&s[11..]))
}
impl Page {
    pub fn decode_selection(self, data:&Value, choice:i32)->Result<Listing,&'static str> {
        if self==Self::News && choice!=0 && data["category"].as_str()!=Some(news_category(choice)) {
            return Err("本机服务未返回所选快讯分类");
        }
        if self==Self::Heatmap && data["days"].as_u64()!=Some(heatmap_days(choice)) {
            return Err("热力图响应日期范围不匹配");
        }
        if self==Self::Rankings {
            let got=data["category"].as_str();
            let correct=match rank_key(choice) {
                "arena"=>matches!(got,Some("arena"|"arena__text__overall")),
                "livebench"=>got==Some("livebench__overall"),
                wanted=>got==Some(wanted),
            };
            if !correct {return Err("当前后端不支持所选榜单，未显示替代榜");}
        }
        if self==Self::Compare {
            let (source,board)=compare_key(choice);
            if data["source"].as_str()!=Some(source) || (source=="arena" && data["board"].as_str()!=Some(board)) {
                return Err("当前后端未返回所选模型目录，未显示替代目录");
            }
        }
        self.decode(data)
    }
    pub fn from_id(id: i32, choice: i32) -> Option<Self> {
        Some(match id { 2=>Self::Briefings,3=>Self::News,4=>Self::Rankings,5=>Self::Compare,6=>Self::Epic,
            7=>Self::Clipboard,8=>Self::Drives,9=>match choice{1=>Self::Hotkeys,2=>Self::ModuleState,_=>Self::Settings},10=>Self::Translate,11=>Self::Models,12=>Self::Heatmap,13=>Self::OpenAi,14=>Self::Antigravity,15=>if choice==8 {Self::NodeHistory}else{Self::Nodes},_=>return None })
    }
    pub fn path(self, query: &str, choice: i32) -> Option<String> {
        let q = enc(&cropped(query.trim(), 160));
        Some(match self {
            Self::Briefings => "/api/ai/briefings?limit=30".into(),
            Self::News => format!("/api/ai/news?category={}&search={q}",news_category(choice)),
            Self::Rankings => format!("/api/ai/rankings?category={}",rank_key(choice)),
            Self::Compare => {let (source,board)=compare_key(choice);format!("/api/ai/models?source={source}&board={board}&limit=160&q={q}")},
            Self::Epic => "/api/games/epic".into(),
            Self::Clipboard => "/api/clipboard/history".into(),
            Self::Drives => "/api/cleaner/drives".into(),
            Self::Settings => "/api/appearance".into(),
            Self::Hotkeys => "/api/hotkeys".into(),
            Self::ModuleState => "/api/modules/state".into(),
            Self::Models => format!("/api/stats/model-sources?days={}",if choice == 1 {30}else{7}),
            Self::Heatmap => format!("/api/stats/daily-heatmap?days={}",heatmap_days(choice)),
            Self::OpenAi | Self::Antigravity => "/api/stats/tools?days=7".into(),
            Self::Nodes => format!("/api/clashnodes/results?filter={}&q={q}",
                ["all","ok","watch","bad","fail","dual","quad","mismatch"].get(choice as usize).unwrap_or(&"all")),
            Self::NodeHistory => "/api/clashnodes/history?limit=30".into(),
            Self::Translate => return None,
        })
    }
    pub fn decode(self, data: &Value) -> Result<Listing, &'static str> {
        if !data.is_object() || data["ok"].as_bool()==Some(false) || data["status"].as_str()==Some("error") {
            return Err("后端返回失败，保留上次数据");
        }
        let mut out = Vec::new();
        let selected = match self {
            Self::Briefings | Self::News | Self::Compare | Self::Nodes => rows(&data["items"])?,
            Self::Rankings => if data.get("data")==Some(&Value::Null) { &[] } else { rows(&data["data"]["items"])? },
            Self::Epic => {
                for (items,label) in [(rows(&data["current"])?,"当前免费"),(rows(&data["upcoming"])?,"即将上线")] {
                    for item in items {
                        let state=value(item,&["status"]);
                        let opt_out=item["optOut"].as_bool().unwrap_or(false);
                        let claimable=label=="当前免费" && matches!(state.as_str(),"unclaimed"|"attempted") && !opt_out && epic_claim_request(&value(item,&["id"])).is_ok();
                        let caption=if label=="当前免费" && !claimable{"当前免费 · 不可领取"}else{label};
                        let tag=if label=="当前免费" && opt_out && state!="claimed" {
                            "已跳过"
                        } else {
                            match state.as_str() {
                                "claimed"=>"已入库", "attempted"=>"可重试", "unclaimed"=>"待领取",
                                "skip_base"=>"需本体", "skip_region"=>"区域不可用", "skip_priced"=>"暂不可领", "abort_price"=>"价格异常",
                                _ if label=="即将上线"=>"预告", _=>"状态未知"
                            }
                        };
                        push(&mut out,item,["title","name"],caption.into(),tag.into(),
                            format!("开始时间　{}\n结束时间　{}", metadata(value(item,&["startDate","start","startAt"]),"未公布"),metadata(value(item,&["endDate","end","endAt"]),"未公布")));
                        if item.is_object() {
                            let row=out.last_mut().unwrap();
                            row.metrics.push(link(item,"url"));
                            let mut add_meta=|key:&str,val:String|{
                                row.metrics.push(Metric{key:key.into(),label:String::new(),unit:String::new(),value:val,preference:0,order:0});
                            };
                            let cat=value(item,&["category"]);
                            add_meta("category",if cat.is_empty(){"weekly".into()}else{cat});
                            let src=value(item,&["source"]);
                            add_meta("source",if src.is_empty(){"weekly".into()}else{src});
                            add_meta("opt_out",if opt_out{"1"}else{"0"}.into());
                            add_meta("region_hint",if item["regionHint"].as_bool().unwrap_or(false){"1"}else{"0"}.into());
                            add_meta("original_price",cropped(&value(item,&["originalPrice"]),40));
                            add_meta("skip_reason",cropped(&value(item,&["skipReason"]),120));
                            add_meta("raw_status",state);
                        }
                    }
                }
                for item in data["history"].as_array().into_iter().flatten().filter(|v|v.is_object()) {
                    push(&mut out,item,["title","name"],"领取记录".into(),"已入库".into(),format!("领取时间　{}\n领取方式　{}",value(item,&["claimedAt"]),value(item,&["method"])));
                    let row=out.last_mut().unwrap();
                    row.id=format!("history:{}:{}",value(item,&["offerId"]),row.id);
                }
                let note=if let Some(error)=data["lastCheckError"].as_str().filter(|s|!s.is_empty()) {format!("上次检测失败 · {}",cropped(error,80))}
                    else {metadata(value(data,&["lastCheck"]),"暂无更新时间")};
                return Ok(Listing { rows: out, note });
            },
            Self::NodeHistory => {
                let mut groups=std::collections::BTreeMap::<&str,Vec<(usize,&Value,Option<&str>)>>::new();
                let rounds=rows(&data["rounds"])?;
                for (index,item) in rounds.iter().enumerate().rev().take(30) {
                    let stamp=item["scanned_at"].as_str().and_then(snapshot_stamp);
                    let (day,when)=stamp.map_or(("",None),|(day,when)|(day,Some(when)));
                    groups.entry(day).or_default().push((index,item,when));
                }
                for (day,items) in groups.into_iter().rev() {
                    let label=if day.is_empty() {"日期未记录"} else {day};
                    out.push(Row{id:format!("history-day:{day}"),title:label.into(),subtitle:"快照日期".into(),
                        tag:format!("{} 轮",items.len()),rank:0,metrics:Vec::new(),free_percent:None,detail:String::new()});
                    for (index,item,when) in items {
                        let counts=&item["counts"]["classification"];
                        let state=match item["trigger"].as_str() {
                            Some("scan")=>"本轮完成",Some("scan_stopped")=>"本轮中止",_=>"结束状态未记录"
                        };
                        let detail=["合格","观察","不合格","查询失败"].map(|key|
                            format!("{key}：{}",counts[key].as_u64().map(|v|v.to_string()).unwrap_or_else(||"—".into())))
                            .join("\n");
                        out.push(Row{id:format!("history-round:{index}"),title:when.unwrap_or("快照时间未记录").into(),
                            subtitle:state.into(),tag:item["node_count"].as_u64().map_or_else(||"节点数未记录".into(),|n|format!("节点 {n}")),
                            rank:0,metrics:Vec::new(),free_percent:None,detail});
                    }
                }
                return Ok(Listing{rows:out,note:"只读本机历史 · 快照时间保留原时区".into()});
            },
            Self::Clipboard => rows(&data["items"])?,
            Self::Drives => rows(&data["drives"])?,
            Self::Settings => {
                let exists = data["exists"].as_bool().ok_or("外观接口缺少配置状态")?;
                let cfg = &data["config"];
                if !cfg.is_object() { return Err("外观接口缺少配置"); }
                for (key,label) in [("theme","主题"),("fontFamily","字体"),("fontScale","字号缩放"),
                    ("bgOpacity","背景不透明度"),("bgBrightness","背景亮度"),("bgZoom","背景缩放"),
                    ("cardOpacity","卡片不透明度"),("cardBlur","卡片模糊")] {
                    if let Some(s)=as_text(&cfg[key]) {
                        let editable=data["editable"].as_bool()==Some(true) && appearance_scalar(key,&s).as_ref()==Ok(&cfg[key]);
                        out.push(Row { id:key.into(),title:label.into(),rank:0,metrics:Vec::new(),free_percent:None,subtitle:String::new(),tag:if editable{"可编辑".into()}else{String::new()},detail:cropped(&s,64) });
                    }
                }
                if out.is_empty() { return Err("外观接口没有可展示的配置"); }
                return Ok(Listing { rows: out, note: if data["editable"].as_bool()==Some(true) {if exists {"正式版外观 · 支持局部保存"}else{"默认外观 · 支持局部保存"}} else if exists {"正式版外观 · 只读"} else {"默认外观 · 尚无可用保存配置"} .into() });
            },
            Self::Hotkeys => {
                let keys=data["hotkeys"].as_object().ok_or("热键接口缺少键位")?;
                let captured=data["captured"].as_bool()==Some(true);
                let editable=data["editable"].as_bool()==Some(true);
                for (id,label) in [("zh","译为中文"),("en","译为英文"),("ocr","文字识别"),("clip","剪贴板历史")] {
                    let key=keys.get(id).and_then(Value::as_str).filter(|s|s.len()<=64 && !s.trim().is_empty()).unwrap_or("未配置");
                    let registration=if captured {data["status"][id].as_bool()} else {None};
                    let state=match registration {Some(true)=>"已注册",Some(false)=>"未注册",None=>"未报告"};
                    out.push(Row{id:id.into(),title:label.into(),rank:0,metrics:Vec::new(),free_percent:None,subtitle:state.into(),tag:if editable&&hotkey_normalize(key).is_ok(){"可改键".into()}else{key.into()},detail:key.into()});
                }
                return Ok(Listing{rows:out,note:if editable{"托盘后台负责注册；原生不抢占系统热键"}else{"只读显示，不占用系统热键"}.into()});
            },
            Self::ModuleState => {
                for module in rows(&data["modules"])?.iter().take(80) {
                    let (Some(installed),Some(core))=(module["installed"].as_bool(),module["core"].as_bool())else{continue;};
                    let state=if core {"内置"}else if installed {"已安装"}else{"未安装"};
                    push(&mut out,module,["name","id"],"模块状态 · 只读".into(),state.into(),state.into());
                }
                return Ok(Listing{rows:out,note:"仅显示安装状态，不展示数据文件".into()});
            },
            Self::Models => {
                let sources=rows(&data["sources"])?;
                // Budget summaries first so even a large first source cannot hide an unavailable last source.
                for (i,src) in sources.iter().enumerate().take(64) {
                    let name=metadata(value(src,&["name","id"]),"未命名来源");
                    let available=src["available"].as_bool();
                    let has_data=src["has_data"].as_bool();
                    let state=match (available,has_data) {
                        (Some(false),_)=>"不可用",(Some(true),Some(false))=>"没有用量",
                        (Some(true),Some(true))=>"来源小计",_=>"状态未报告"
                    };
                    let totals=if available==Some(true) && has_data==Some(true) {
                        format!("请求：{}\\n会话：{}\\nToken：{}",value(src,&["requests"]),value(src,&["sessions"]),value(src,&["total_tokens"]))
                    } else {value(src,&["reason"])};
                    out.push(Row{id:format!("source-{i}"),title:cropped(&name,120),subtitle:"模型来源".into(),rank:0,metrics:Vec::new(),free_percent:None,tag:state.into(),detail:cropped(&metadata(totals,state),500)});
                }
                for (i,src) in sources.iter().enumerate().take(64) {
                    if src["available"].as_bool()==Some(false) || src["has_data"].as_bool()==Some(false) {continue;}
                    let name=value(src,&["name","id"]);
                    let Some(models)=src["models"].as_array() else {continue;};
                    for (j,m) in models.iter().enumerate().take(100) {
                        if out.len()>=240 {break;}
                        let before=out.len();
                        push(&mut out,m,["model","name"],name.clone(),value(m,&["total_tokens","total"]),score_detail(m));
                        if out.len()>before {out[before].id=format!("model-{i}-{j}");}
                    }
                }
                return Ok(Listing{rows:out,note:metadata(value(data,&["generated_at"]),"暂无更新时间")});
            },
            Self::Heatmap => {
                if data["available"].as_bool()==Some(false){return Err("用量数据暂不可用");}
                let entries=rows(&data["entries"])?;
                let limit=data["days"].as_u64().unwrap_or(366);
                if !(7..=366).contains(&limit) || entries.len() as u64>limit{return Err("热力图超出日期范围");}
                let valid_date=|s:&str| {
                    let b=s.as_bytes();
                    b.len()==10 && b[4]==b'-' && b[7]==b'-' &&
                    b.iter().enumerate().all(|(i,c)|i==4 || i==7 || c.is_ascii_digit())
                };
                for day in entries {
                    let date=day["date"].as_str().filter(|s|valid_date(s)).ok_or("热力图条目日期无效")?;
                    if data["start_date"].as_str().is_some_and(|d|date<d) || data["end_date"].as_str().is_some_and(|d|date>d) {
                        return Err("热力图条目日期超出范围");
                    }
                    let s=day["sources"].as_object().ok_or("热力图来源格式不兼容")?;
                    let total=if s.is_empty(){None}else{s.values().try_fold(0u64,|sum,v|sum.checked_add(v["total"].as_u64()?))};
                    let render=|n:Option<u64>|n.map(|x|x.to_string()).unwrap_or_else(||"—".into());
                    let detail=s.iter().map(|(k,v)|format!("{}：{}",k,render(v["total"].as_u64()))).collect::<Vec<_>>().join("\n");
                    out.push(Row{id:date.into(),title:date.into(),subtitle:format!("{} 个来源",s.len()),rank:0,metrics:Vec::new(),free_percent:None,tag:render(total),detail:cropped(&detail,5000)});
                }
                out.sort_unstable_by(|a,b|b.id.cmp(&a.id));
                if out.windows(2).any(|w|w[0].id==w[1].id){return Err("热力图条目日期重复");}
                let note=if out.is_empty(){"所选范围没有用量记录".into()}else{metadata(value(data,&["generated_at"]),"暂无更新时间")};
                return Ok(Listing{rows:out,note});
            },
            Self::OpenAi | Self::Antigravity => {
                let expected=if self==Self::OpenAi {"codex"} else {"antigravity"};
                for item in rows(&data["tools"])? {
                    let k=value(item,&["group","app_type","name"]).to_ascii_lowercase();
                    if !k.contains(expected) {continue;}
                    let detail=format!("请求：{}\nToken：{}",
                        metadata(value(item,&["requests"]),"无数据"),metadata(value(item,&["total_tokens"]),"无数据"));
                    push(&mut out,item,["name","group"],"7 天本机用量".into(),String::new(),detail);
                }
                return Ok(Listing{rows:out,note:"仅显示本机用量，不读取账号凭据".into()});
            },
            Self::Translate => return Err("此页面需显式提交翻译"),
        };
        let mut ordered=selected.iter().collect::<Vec<_>>();
        if self==Self::News || self==Self::Briefings {
            ordered.sort_by(|a,b| b["published_at"].as_str().unwrap_or("").cmp(a["published_at"].as_str().unwrap_or("")));
        }
        for item in ordered.into_iter().take(240) {
            let (names,sub,tag,detail) = match self {
                Self::Briefings => {
                    let mut sections = Vec::new();
                    let summary=value(item,&["summary"]);
                    if !summary.is_empty() { sections.push(summary); }
                    for sec in item["sections"].as_array().into_iter().flatten().take(24) {
                        let heading=value(sec,&["heading"]);
                        if !heading.is_empty(){ sections.push(format!("{}{heading}",crate::ai_epic::HEADING)); }
                        if let Some(url)=sec["links"].as_array().into_iter().flatten()
                            .find_map(|l| l["url"].as_str().filter(|u| crate::pages::web_url(u)))
                        {
                            sections.push(format!("{}{url}",crate::ai_epic::LINK));
                        }
                        for line in sec["paragraphs"].as_array().into_iter().flatten().take(8).filter_map(as_text) { sections.push(line); }
                    }
                    (["title","name"],value(item,&["published_at","date"]),value(item,&["category"]),sections.join("\n\n"))
                },
                Self::News => {
                    let date=value(item,&["published_at","time"]);
                    let source=value(item,&["source"]);
                    let stamp=if date.is_empty(){source}else if source.is_empty(){date}else{format!("{date} · {source}")};
                    let mut detail=value(item,&["summary_zh","summary","description"]);
                    let tags=item["tags"].as_array().into_iter().flatten().filter_map(as_text).take(10).collect::<Vec<_>>();
                    if !tags.is_empty() {detail.push_str(&format!("\n\n#{}",tags.join("   #")));}
                    for (zh,original) in [("title_zh","title"),("summary_zh","summary")] {
                        if item[zh].as_str().is_some_and(|s|!s.is_empty()) && item[zh]!=item[original] {
                            detail.push_str(&format!("\n\n{}",value(item,&[original])));
                        }
                    }
                    let badge=value(item,&["category_name","category"]);
                    (["title_zh","title"],stamp,if item["hot"]==true {format!("热门 · {badge}")}else{badge},detail)
                },
                Self::Rankings => (["model","name"],value(item,&["org","provider","company"]),value(item,&["score","elo","value","rating"]),score_detail(item)),
                Self::Compare => (["name","model"],value(item,&["org","provider"]),String::new(),score_detail(item)),
                Self::Nodes => {
                    let country=metadata(value(item,&["country","country_code"]),"未知");
                    let delay=item["delay_ms"].as_u64().map(|n|format!("{n} ms")).unwrap_or_else(||"未测".into());
                    let mut detail=format!("地区：{country}\n延迟：{delay}");
                    for (k,label) in [("ip_redacted","脱敏出口"),("fraud_score","风险分"),("source_used","来源"),("checked_at","检测时间"),("ipapi_isp","运营商")]{
                        if let Some(v)=as_text(&item[k]){detail.push_str(&format!("\n{label}：{v}"));}
                    }
                    for (k,label) in [("is_residential","住宅"),("is_native","原生"),("is_broadcast","广播"),("dual_green","双绿"),("four_green","四绿"),("label_mismatch","标签不符")]{
                        if let Some(v)=item[k].as_bool(){detail.push_str(&format!("\n{label}：{}",if v{"是"}else{"否"}));}
                    }
                    (["display_name","name"],format!("{country} · {delay}"),value(item,&["classification"]),detail)
                },
                Self::Clipboard => {
                    let text=value(item,&["text","preview"]);
                    let count=item["chars"].as_u64().unwrap_or_else(||text.chars().count() as u64);
                    let badge=if item["truncated"].as_bool()==Some(true) {"已截断"} else {"文本"};
                    let age=item["ts"].as_f64().and_then(|t|{
                        let elapsed=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64()-t;
                        (t>0. && elapsed>=0.).then(||match elapsed as u64 {
                            0..=59=>"刚刚".into(), n @ 60..=3599=>format!("{} 分钟前",n/60),
                            n @ 3600..=86399=>format!("{} 小时前",n/3600), n=>format!("{} 天前",n/86400),
                        })
                    });
                    let mut desc=format!("{count} 字符");
                    if let Some(age)=age {desc.push_str(&format!("  ·  {age}"));}
                    (["text","preview"],desc,badge.into(),text)
                },
                Self::Drives => {
                    let free=item["free"].as_u64().or_else(||item["free_bytes"].as_u64());
                    let badge=free.map(|v|format!("{:.1} GiB 可用",v as f64/1073741824.0)).unwrap_or_else(||"容量不可用".into());
                    let detail=format!("容量：{} 字节\n可用：{} 字节",metadata(value(item,&["total","total_bytes"]),"未知"),metadata(value(item,&["free","free_bytes"]),"未知"));
                    (["drive","root"],value(item,&["label","type_name"]),badge,detail)
                },
                _ => unreachable!(),
            };
            let before = out.len();
            push(&mut out,item,names,sub,tag,detail);
            if self==Self::Nodes && out.len()>before {
                out[before].id=value(item,&["fingerprint","probe_name","display_name","name"]);
            } else if self==Self::News && out.len()>before {
                out[before].metrics.push(link(item,"source_url"));
                if let Some(url)=item["image"].as_str().filter(|s|crate::pages::web_url(s)) {
                    out[before].metrics.push(Metric{key:"picture".into(),value:url.into(),label:String::new(),unit:String::new(),preference:0,order:0});
                }
            } else if self == Self::Rankings && out.len() > before {
                out[before].rank = explicit_rank(item);
                // Only AA's legacy label comes from isOpenWeights, not a license review.
                if data["category"].as_str()==Some("aa_index") && match item.get("open_weights") {
                    Some(v)=>v.as_bool()==Some(true),
                    None=>item["license"].as_str()==Some("开源"),
                } {
                    out[before].metrics.push(open_weights_metric(true));
                }
            } else if self == Self::Compare && out.len() > before {
                out[before].metrics = catalog_metrics(data,item);
            } else if self==Self::Drives && out.len()>before {
                let drive=out[before].title.trim_end_matches(['\\','/']);
                if drive.len()==2 && drive.as_bytes()[0].is_ascii_alphabetic() && drive.ends_with(':'){
                    out[before].id=format!("{drive}\\");
                }
                let available=item["free"].as_u64().or_else(||item["free_bytes"].as_u64());
                let total=item["total"].as_u64().or_else(||item["total_bytes"].as_u64());
                out[before].free_percent=free_percent(available,total);
            } else if self==Self::Clipboard && out.len()>before {
                // The history API stores up to 20,000 characters per item.
                out[before].detail=cropped(&value(item,&["text","preview"]),20_000);
            }
        }
        let note=if self==Self::Rankings {
            if data["data"].is_null() {"所选榜单暂无缓存".into()}
            else {
                let rank=&data["data"];
                let source=match rank["source"].as_str(){Some("live")=>"已抓取缓存",Some("snapshot")=>"内置快照",_=>"来源未标注"};
                format!("{source} · {}",metadata(value(rank,&["updated_at"]),"暂无更新时间"))
            }
        } else if self==Self::Briefings && out.is_empty() {"暂无每日要闻缓存；不影响实时快讯".into()}
        else if self==Self::Compare && out.is_empty() {"所选目录暂无匹配模型".into()}
        else if self==Self::Clipboard {
            match data["enabled"].as_bool() {Some(true)=>"监听开启",Some(false)=>"监听暂停",None=>"监听状态未知"}.into()
        } else {metadata(value(data,&["updated_at","source_updated_at"]),"暂无更新时间")};
        Ok(Listing { rows: out, note })
    }
}
fn link(item:&Value,key:&str)->Metric {
    let url=item[key].as_str().filter(|s|crate::pages::web_url(s)).unwrap_or_default();
    Metric {key:"url".into(),value:url.into(),label:String::new(),unit:String::new(),preference:0,order:0}
}
fn open_weights_metric(open:bool)->Metric {
    Metric{key:"open_weights".into(),label:"开放权重".into(),unit:String::new(),value:if open {"是"}else{"否"}.into(),preference:0,order:7}
}
fn catalog_metrics(catalog: &Value, item: &Value) -> Vec<Metric> {
    let source = catalog["source"].as_str().unwrap_or("");
    let mut out = Vec::new();
    let mut add=|key: &str,label: &str,unit: &str,raw: &Value,preference: i32,order: usize| {
        let Some(v)=as_text(raw) else {return;};
        if v.len()>40 || !v.trim().parse::<f64>().is_ok_and(f64::is_finite) {return;}
        out.push(Metric{key:key.into(),label:label.into(),unit:unit.into(),value:v,preference,order});
    };
    if source=="aa" {
        for (order,(key,label,unit,pref)) in [
            ("intelligence","智能指数","分",1),("speed","输出速度","tok/s",1),
            ("price_in","输入价格","USD / 1M",-1),("price_out","输出价格","USD / 1M",-1),
            ("context","上下文长度","tokens",1),("ttft","首字延迟","s",-1),
        ].into_iter().enumerate() {
            add(key,label,unit,&item[key],pref,order);
        }
        add("cost_per_task","v5 全套评测总费","USD",&item["cost_per_task"],-1,8);
        add("time_per_task","v5 全套评测耗时","s",&item["time_per_task"],-1,9);
    } else {
        for (order,(key,label,unit,pref)) in [
            ("overall","综合评分","",1),("rank","综合榜名次","",-1),
            ("cost","评测费用","USD",-1),("latency","平均耗时","s",-1),
        ].into_iter().enumerate() {
            add(key,label,unit,&item[key],pref,order);
        }
    }
    for (i,dim) in catalog["dimensions"].as_array().into_iter().flatten().take(36).enumerate() {
        let (Some(key),Some(unit))=(dim["key"].as_str(),dim["unit"].as_str()) else {continue;};
        if key.is_empty() || key.len()>80 || unit.trim().is_empty() || unit.len()>48 {continue;}
        let name=value(dim,&["label","english"]);
        let label=cropped(if name.is_empty(){key}else{&name},36);
        add(&format!("cap:{key}"),&label,unit,&item["cap"][key],1,16+i);
    }
    if source=="aa" {
        let num = |k: &str| item[k].as_f64().filter(|x| x.is_finite());
        let (pin, pout) = (num("price_in"), num("price_out"));
        if pin.is_some() || pout.is_some() {
            let avg = (pin.unwrap_or(0.0) + pout.unwrap_or(0.0)) / 2.0;
            if avg > 0.0 {
                let avg_str = if avg >= 0.01 { format!("{avg:.2}") } else { format!("{avg:.3}") };
                out.push(Metric{key:"price_avg".into(),label:"综合均价".into(),unit:"USD / 1M".into(),value:avg_str,preference:-1,order:10});
                if let Some(intel) = num("intelligence") {
                    let val = ((intel / avg) * 10.0).round() / 10.0;
                    out.push(Metric{key:"value".into(),label:"极致性价比".into(),unit:"点/$".into(),value:format!("{val:.1}"),preference:1,order:11});
                }
            }
        }
    }
    if let Some(open)=item["open_weights"].as_bool() {
        out.push(open_weights_metric(open));
    }
    if let Some(reasoning)=item["reasoning"].as_bool() {
        out.push(Metric{key:"reasoning".into(),label:"推理模式".into(),unit:String::new(),value:if reasoning{"深度思考"}else{"非思考"}.into(),preference:0,order:12});
    }
    out
}
fn explicit_rank(item: &Value) -> i32 {
    let val = &item["rank"];
    val.as_i64().and_then(|n| i32::try_from(n).ok())
        .or_else(|| val.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|&n| n > 0).unwrap_or(0)
}
fn score_detail(item: &Value) -> String {
    let mut lines=Vec::new();
    for key in ["scores","metrics","ratings","cap","benchmarks"] {
        if let Some(scores)=item[key].as_object() {
            for (k,v) in scores.iter().take(48) { if let Some(v)=as_text(v){lines.push(format!("{k}: {v}"));} }
        }
    }
    for (key,label) in [("rank","名次"),("score","分数"),("elo","Elo"),("value","指标值"),("rating","评分"),
        ("win_rate","胜率"),("votes","投票数"),("license","许可标记"),("intelligence","智能指数"),
        ("context_window","上下文"),("context","上下文"),("input_price","输入价格"),("output_price","输出价格"),
        ("price_in","输入价格"),("price_out","输出价格"),("speed","速度"),("ttft","首字延迟"),("description","说明")] {
        if let Some(v)=as_text(&item[key]) { lines.push(format!("{label}　{v}")); }
    }
    if lines.is_empty() { value(item,&["description","summary"]) } else { lines.join("\n") }
}
fn push(out:&mut Vec<Row>, item:&Value, names:[&str;2], sub:String, tag:String, detail:String) {
    if !item.is_object() { return; }
    let id=value(item,&["id","session_id","slug","model","name"]);
    out.push(Row {
        id:if id.is_empty(){format!("row-{}",out.len())}else{id},
        title:cropped(&metadata(value(item,&names),"未命名"),120),
        subtitle:cropped(&sub,160),rank:0,metrics:Vec::new(),free_percent:None,tag:cropped(&tag,24),detail:cropped(&detail,5000)
    });
}
pub fn clipboard_text_matches(title:&str,detail:&str,query:&str) -> bool {
    title.to_lowercase().contains(query) || detail.to_lowercase().contains(query)
}
pub fn translation(text: &str, to: i32) -> Result<Value, &'static str> {
    let text=text.trim();
    if text.is_empty(){return Err("先输入待翻译的文字");}
    if text.chars().count()>crate::tools_redesign::TRANSLATION_LIMIT{return Err("一次最多翻译 5000 字");}
    Ok(json!({"text":text,"to":if to==1 {"en"}else{"zh"},"engine":"local"}))
}
pub fn translation_result(data:&Value, expected:&Value) -> Result<String, &'static str> {
    engine_result(data,expected,"local")
}
pub fn engine_result(data:&Value,expected:&Value,engine:&str)->Result<String,&'static str>{
    if data["engine"].as_str()!=Some(engine) {return Err(if engine=="local" {"服务没有确认使用本地引擎"}else{"服务返回的翻译引擎不匹配"});}
    if data["to"].as_str().zip(expected.as_str()).is_none_or(|(actual, requested)|actual!=requested) { return Err("服务返回的目标语言不匹配"); }
    data["translation"].as_str().map(str::to_owned).filter(|s|!s.trim().is_empty()).ok_or("未返回译文")
}
fn appearance_scalar(key:&str, text:&str)->Result<Value,&'static str>{
    let allowed=match key {
        "theme"=>matches!(text,"dark"|"light"|"ocean"|"violet"|"forest"|"sepia"|"slate"|"warp"),
        "fontFamily"=>matches!(text,"default"|"yahei"|"simsun"|"kaiti"),
        "fontScale"=>matches!(text,"0.85"|"0.9"|"1"|"1.1"|"1.25"|"1.4"|"1.55"|"1.75"),
        "cardOpacity"|"cardBlur"=>{
            let high=if key=="cardOpacity"{100}else{24};
            let n=text.parse::<u32>().ok().filter(|n|*n<=high && n.to_string()==text).ok_or("外观数值无效")?;
            return Ok(json!(n))
        },
        _=>false,
    };
    if allowed {Ok(json!(text))}else{Err("外观字段或值无效")}
}
pub fn appearance_patch_request(key:&str,expected:&str,replacement:&str)->Result<Value,&'static str>{
    let before=appearance_scalar(key,expected)?;
    let after=appearance_scalar(key,replacement)?;
    if before==after{return Err("配置值未变化")}
    Ok(json!({"expected":{(key):before},"patch":{(key):after}}))
}
pub fn appearance_patch_result(data:&Value,key:&str,request:&Value)->Result<Listing,&'static str>{
    let wanted=request["patch"].get(key).ok_or("保存请求缺少字段")?;
    if data["ok"].as_bool()!=Some(true)||data["editable"].as_bool()!=Some(true)
        ||data["config"].get(key)!=Some(wanted){return Err("保存结果未确认；请刷新")}
    let mut listing=Page::Settings.decode(data)?;
    listing.note="局部外观配置已确认；原生窗口暂不跟随".into();
    Ok(listing)
}

pub fn epic_claim_request(id:&str)->Result<Value,&'static str>{
    if !(1..=160).contains(&id.len()) || !id.bytes().all(|b|b.is_ascii_alphanumeric() || b"-_:.%".contains(&b)) { return Err("无效的活动标识"); }
    Ok(json!({"offerIds":[id]}))
}

pub fn epic_optout_request(ids:&[String],opt_out:bool)->Result<Value,&'static str>{
    if ids.is_empty() || ids.iter().any(|id|epic_claim_request(id).is_err()) { return Err("无效的活动标识"); }
    Ok(json!({"offerIds":ids,"optOut":opt_out}))
}

pub fn hotkey_normalize(value:&str)->Result<String,&'static str>{
    if value.len()>64 || !value.is_ascii(){return Err("键位格式无效");}
    let parts=value.split('+').map(|p|p.trim().to_ascii_lowercase()).collect::<Vec<_>>();
    if parts.len()<2{return Err("需要修饰键");}
    let (key,mods)=parts.split_last().ok_or("键位格式无效")?;
    let order=["ctrl","alt","shift","win"];
    if mods.iter().any(|m|!order.contains(&m.as_str())) || mods.iter().enumerate().any(|(i,m)|mods[..i].contains(m)){return Err("修饰键无效或重复");}
    let one=key.len()==1&&key.as_bytes()[0].is_ascii_alphanumeric();
    let named=["f1","f2","f3","f4","f5","f6","f7","f8","f9","f10","f11","f12","up","down","left","right","home","end","pgup","pgdn","ins","del","space","tab"].contains(&key.as_str());
    if !one&&!named{return Err("主键不支持");}
    let mut normalized=order.into_iter().filter(|m|mods.iter().any(|x|x==m)).collect::<Vec<_>>();
    normalized.push(key.as_str());
    Ok(normalized.join("+"))
}
pub fn hotkey_patch_request(action:&str,expected:&str,value:&str)->Result<Value,&'static str>{
    let field=match action{"zh"=>"hotkey_zh","en"=>"hotkey_en","ocr"=>"hotkey_ocr","clip"=>"hotkey_clip",_=>return Err("未知热键")};
    let old=hotkey_normalize(expected)?;
    let new=hotkey_normalize(value)?;
    if old==new{return Err("键位未变化");}
    Ok(serde_json::json!({"key":field,"expected":expected,"value":new}))
}
pub fn hotkey_patch_result(data:&Value,action:&str,request:&Value)->Result<Listing,&'static str>{
    if data["ok"].as_bool()!=Some(true)||data["editable"].as_bool()!=Some(true)||data["hotkeys"][action]!=request["value"]{return Err("保存未确认；请刷新");}
    let mut listing=Page::Hotkeys.decode(data)?;
    let row=listing.rows.iter().find(|r|r.id==action).ok_or("保存未确认；请刷新")?;
    listing.note=format!("键位已保存；注册状态：{}",row.subtitle);
    Ok(listing)
}

pub fn clipboard_mutation_request(action:&str,id:&str,enabled:bool,confirmed:bool)->Result<Value,&'static str>{
    match action {
        "toggle" if id.is_empty()=>Ok(json!({"action":"toggle","enabled":enabled})),
        "delete" if confirmed=>id.parse::<u64>().ok().filter(|x|*x>0).map(|x|json!({"action":"delete","id":x})).ok_or("无有效条目"),
        "clear" if confirmed&&id.is_empty()=>Ok(json!({"action":"clear"})),
        _=>Err("操作无效或尚未独立确认"),
    }
}
pub fn clipboard_mutation_ack(request:&Value,reply:&Value)->Result<(),&'static str>{
    if reply["ok"].as_bool()!=Some(true){return Err("操作未确认；请刷新")}
    match request["action"].as_str(){
        Some("toggle") if reply["enabled"].as_bool()==request["enabled"].as_bool()&&reply["enabled"].is_boolean()=>Ok(()),
        Some("delete") if reply["deleted"].is_boolean()=>Ok(()),
        Some("clear")=>Ok(()),
        _=>Err("操作应答无效；请刷新"),
    }
}
pub fn clipboard_mutation_readback(request:&Value,reply:&Value,data:&Value)->Result<(Listing,String),&'static str>{
    clipboard_mutation_ack(request,reply)?;
    if data["ok"].as_bool()!=Some(true)||!data["enabled"].is_boolean(){return Err("应答已收到；状态未确认，请刷新")}
    let listing=Page::Clipboard.decode(data)?;
    let message=match request["action"].as_str(){
        Some("toggle") if data["enabled"]==request["enabled"]=>if data["enabled"]==true{"监听已开启"}else{"监听已暂停 · 历史保留"},
        Some("delete") if !data["items"].as_array().is_some_and(|items|items.iter().any(|item|item["id"].as_u64()==request["id"].as_u64()))=>
            if reply["deleted"]==true{"所选历史已删除"}else{"所选历史已不存在"},
        Some("clear") if listing.rows.is_empty()&&data["items"].as_array().is_some_and(|items|items.is_empty())=>"全部剪贴板历史已清空",
        _=>Err("已收到操作应答；回读不一致，请刷新")?,
    };
    Ok((listing,message.into()))
}

pub fn copy_request(id:&str) -> Result<Value,&'static str> {
    id.parse::<u64>().ok().filter(|x|*x>0).map(|id|json!({"action":"copy","id":id})).ok_or("先选择有效的剪贴板条目")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn native_hotkeys_validate_and_require_readback(){
        assert_eq!(hotkey_normalize("Shift + Ctrl + Q").unwrap(),"ctrl+shift+q");
        for bad in ["q","ctrl+ctrl+q","x+q","ctrl+f13","ctrl+","ctrl+q+e"]{assert!(hotkey_normalize(bad).is_err());}
        assert!(hotkey_patch_request("zh","Ctrl+Q","ctrl+q").is_err());
        assert!(hotkey_patch_request("unknown","Ctrl+Q","ctrl+e").is_err());
        let req=hotkey_patch_request("zh","Ctrl+Alt+Q","Shift+Ctrl+Q").unwrap();
        assert_eq!(req,json!({"key":"hotkey_zh","expected":"Ctrl+Alt+Q","value":"ctrl+shift+q"}));
        let mut data=json!({"ok":true,"editable":true,"hotkeys":{"zh":"ctrl+shift+q"},"captured":false});
        let got=hotkey_patch_result(&data,"zh",&req).unwrap();
        assert_eq!(got.rows[0].tag,"可改键");assert!(got.note.contains("未报告"));
        data["hotkeys"]["zh"]=json!("ctrl+q");
        assert!(hotkey_patch_result(&data,"zh",&req).is_err());
        data["editable"]=json!(false);
        assert_ne!(Page::Hotkeys.decode(&data).unwrap().rows[0].tag,"可改键");
    }
    #[test] fn clipboard_mutations_require_explicit_scoped_confirmation(){
        assert_eq!(clipboard_mutation_request("toggle","",false,false).unwrap(),json!({"action":"toggle","enabled":false}));
        assert!(clipboard_mutation_request("delete","1",false,false).is_err());
        assert!(clipboard_mutation_request("clear","",false,false).is_err());
        assert!(clipboard_mutation_request("clear","1",false,true).is_err());
        assert!(clipboard_mutation_request("delete","0",false,true).is_err());
        assert_eq!(clipboard_mutation_request("delete","2",false,true).unwrap(),json!({"action":"delete","id":2}));
        assert_eq!(clipboard_mutation_request("clear","",false,true).unwrap(),json!({"action":"clear"}));
    }
    #[test] fn clipboard_mutation_readback_never_confuses_ack_with_state(){
        let clear=json!({"action":"clear"});
        let ack=json!({"ok":true});
        let empty=json!({"ok":true,"enabled":true,"items":[]});
        assert!(clipboard_mutation_readback(&clear,&ack,&empty).is_ok());
        assert!(clipboard_mutation_readback(&clear,&ack,&json!({"ok":true,"enabled":true,"items":[{"id":1,"text":"new"}]})).is_err());
        let toggle=json!({"action":"toggle","enabled":false});
        assert!(clipboard_mutation_ack(&toggle,&json!({"ok":true,"enabled":true})).is_err());
        assert!(clipboard_mutation_readback(&toggle,&json!({"ok":true,"enabled":false}),&empty).is_err());
        let deletion=json!({"action":"delete","id":2});
        assert!(clipboard_mutation_ack(&deletion,&ack).is_err());
        assert!(clipboard_mutation_readback(&deletion,&json!({"ok":true,"deleted":true}),&json!({"ok":true,"enabled":true,"items":[{"id":2,"text":"still present"}]})).is_err());
        assert!(clipboard_mutation_readback(&deletion,&json!({"ok":true,"deleted":false}),&empty).unwrap().1.contains("已不存在"));
    }
    #[test] fn appearance_request_scopes_and_types(){
        assert_eq!(appearance_patch_request("fontScale","1","1.1").unwrap(),json!({"expected":{"fontScale":"1"},"patch":{"fontScale":"1.1"}}));
        for valid in ["0.85", "1.4", "1.55", "1.75"] {
            assert!(appearance_patch_request("fontScale", "1.25", valid).is_ok());
        }
        assert!(appearance_patch_request("fontScale", "1.25", "2.0").is_err());
        assert_eq!(appearance_patch_request("cardBlur","0","24").unwrap(),json!({"expected":{"cardBlur":0},"patch":{"cardBlur":24}}));
        for (k,a,b) in [("theme","dark","wrong"),("fontScale","1","1"),("cardOpacity","0","101"),("cardBlur","0","25"),("cardBlur","0","01"),("bgImage","","x")] {
            assert!(appearance_patch_request(k,a,b).is_err());
        }
    }
    #[test] fn appearance_editable_requires_explicit_snapshot_and_ack(){
        let old=Page::Settings.decode(&json!({"exists":true,"config":{"fontScale":"1","cardBlur":0}})).unwrap();
        assert!(old.rows.iter().all(|r|r.tag.is_empty()));
        let snapshot=json!({"ok":true,"exists":true,"editable":true,"config":{"fontScale":"1.1","cardBlur":0,"bgOpacity":50}});
        let request=appearance_patch_request("fontScale","1","1.1").unwrap();
        let listing=appearance_patch_result(&snapshot,"fontScale",&request).unwrap();
        assert_eq!(listing.rows.iter().find(|r|r.id=="fontScale").unwrap().tag,"可编辑");
        assert!(listing.rows.iter().find(|r|r.id=="bgOpacity").unwrap().tag.is_empty());
        assert!(appearance_patch_result(&json!({"ok":true,"exists":true,"editable":true,"config":{"fontScale":"1"}}),"fontScale",&request).is_err());
        assert!(appearance_patch_result(&json!({"ok":false,"exists":true,"editable":true,"config":{"fontScale":"1.1"}}),"fontScale",&request).is_err());
    }
    #[test] fn routes_allow_only_fixed_endpoints_and_encoded_queries(){
        let p=Page::News.path("中&category=bad#x",0).unwrap();
        assert_eq!(p,"/api/ai/news?category=all&search=%E4%B8%AD%26category%3Dbad%23x");
        assert!(Page::Rankings.path("",9).unwrap().ends_with("aa_index"));
        assert!(Page::Translate.path("x",0).is_none());
    }
    #[test] fn accepted_schemas_render_only_whitelisted_fields(){
        let examples=[
            (Page::Briefings,json!({"items":[{"title":"issue","sections":[{"heading":"section","paragraphs":["prose"]}]}]}),"issue","prose"),
            (Page::News,json!({"items":[{"title":"en","title_zh":"中","summary":"S","api_key":"excluded"}]}),"中","S"),
            (Page::Rankings,json!({"data":{"items":[{"model":"m","score":98.2}]}}),"m","98.2"),
            (Page::Compare,json!({"items":[{"name":"m","scores":{"coding":90}}]}),"m","coding"),
            (Page::Epic,json!({"current":[{"title":"game","endDate":"T2"}],"upcoming":[]}),"game","T2"),
            (Page::Clipboard,json!({"items":[{"id":7,"text":"fixture"}]}),"fixture","fixture"),
            (Page::Drives,json!({"drives":[{"root":"D:\\","free_bytes":45}]}),"D:\\","45"),
            (Page::Settings,json!({"exists":true,"config":{"theme":"dark","bgImage":"excluded","dashboardCards":{"x":"excluded"}}}),"主题","dark"),
        ];
        for (page,data,title,detail) in examples {
            let got=page.decode(&data).unwrap();
            assert_eq!(got.rows[0].title,title);
            assert!(got.rows[0].detail.contains(detail));
            assert!(!format!("{got:?}").contains("excluded"));
        }
    }
    #[test] fn real_empty_and_invalid_responses_are_distinct(){
        assert!(Page::News.decode(&json!({"items":[]})).unwrap().rows.is_empty());
        assert!(Page::News.decode(&json!({"items":null})).is_err());
        assert!(Page::Rankings.decode(&json!({"status":"ok","data":null})).unwrap().rows.is_empty());
        assert!(Page::Clipboard.decode(&json!({"ok":false,"items":[]})).is_err());
        assert!(Page::Settings.decode(&json!({"theme":"dark"})).is_err());
        assert!(Page::Settings.decode(&json!({"exists":false,"config":{}})).is_err());
        let defaults=Page::Settings.decode(&json!({"exists":false,"config":{"theme":"dark","fontScale":"1.1","cardOpacity":90}})).unwrap();
        assert!(defaults.note.contains("默认"));
        assert_eq!(defaults.rows[1].detail,"1.1");
        assert_eq!(defaults.rows[2].detail,"90");
    }
    #[test] fn usage_sources_heatmap_and_claim_are_bounded(){
        let got=Page::Models.decode(&json!({"sources":[{"name":"Codex","models":[{"model":"fixture","total_tokens":27}]}]})).unwrap();
        assert_eq!(got.rows[1].tag,"27");
        let data=json!({"sources":[{"id":"good","name":"active","available":true,"has_data":true,"requests":3,"sessions":1,"total_tokens":27,"models":[{"model":"shared","total_tokens":27}]},
            {"id":"empty","available":true,"has_data":false,"reason":"no activity","models":[]},
            {"id":"dead","available":false,"has_data":false,"reason":"reader offline","models":[{"model":"ignore me"}]},
            {"id":"other","available":true,"has_data":true,"models":[{"model":"shared","total_tokens":3}]}]});
        let rows=Page::Models.decode(&data).unwrap().rows;
        assert_eq!(rows.len(),6);
        assert_eq!(rows[1].tag,"没有用量");
        assert_eq!(rows[2].detail,"reader offline");
        assert_ne!(rows[4].id,rows[5].id);
        let got=Page::Heatmap.decode(&json!({"entries":[{"date":"2026-12-20","sources":{"codex":{"total":39},"claude":{"total":3}}}]})).unwrap();
        assert_eq!(got.rows[0].tag,"42");
        assert_eq!(epic_claim_request("publisher:offer-3").unwrap(),json!({"offerIds":["publisher:offer-3"]}));
        assert_eq!(epic_claim_request("extra:wows%E2%80%94epic").unwrap(),json!({"offerIds":["extra:wows%E2%80%94epic"]}));
        assert!(epic_claim_request("").is_err());
        assert_eq!(epic_optout_request(&["g1".into(),"g2".into()],true).unwrap(),json!({"offerIds":["g1","g2"],"optOut":true}));
        assert!(epic_optout_request(&[],true).is_err());
    }
    #[test] fn news_category_matches_and_latest_stays_first() {
        assert!(Page::News.path("a&b",2).unwrap().ends_with("category=dev&search=a%26b"));
        let got=json!({"category":"dev","items":[
            {"id":"old","title":"older","source":"RSS","published_at":"2026-02-15"},
            {"id":"new","title":"newer","source":"RSS","published_at":"2026-02-17"}
        ]});
        let l=Page::News.decode_selection(&got,2).unwrap();
        assert_eq!(l.rows[0].id,"new");
        assert_eq!(l.rows[0].subtitle,"2026-02-17 · RSS");
        assert!(Page::News.decode_selection(&got,1).is_err());
    }
    #[test] fn heatmap_keeps_all_days_and_preserves_unknown() {
        let mut entries=Vec::new();
        for (m,n) in [31,28,31,30,31,30,31,31,30,31,30,31].into_iter().enumerate() {
            for d in 1..=n {entries.push(json!({"date":format!("2026-{:02}-{d:02}",m+1),"sources":{"codex":{"total":0}}}));}
        }
        entries.reverse();
        entries[0]["sources"]["other"]=json!({});
        let reply=json!({"days":365,"start_date":"2026-01-01","end_date":"2026-12-31","entries":entries});
        let rows=Page::Heatmap.decode_selection(&reply,4).unwrap().rows;
        assert_eq!(rows.len(),365);
        assert_eq!((rows[0].id.as_str(),rows[0].tag.as_str()),("2026-12-31","—"));
        assert_eq!((rows[364].id.as_str(),rows[364].tag.as_str()),("2026-01-01","0"));
        assert!(Page::Heatmap.decode_selection(&reply,2).is_err());
        let empty=json!({"days":180,"entries":[]});
        assert!(Page::Heatmap.decode_selection(&empty,3).unwrap().note.contains("没有用量记录"));
    }
    #[test] fn model_board_identity_rejects_fallback_and_distinguishes_empty_cache(){
        let empty=json!({"category":"arena__text__coding","data":null});
        let got=Page::Rankings.decode_selection(&empty,4).unwrap();
        assert!(got.rows.is_empty() && got.note.contains("暂无缓存"));
        assert!(Page::Rankings.decode_selection(&empty,5).is_err());
        let snapshot=json!({"category":"arena","data":{"source":"snapshot","updated_at":"2026-01-20","items":[]}});
        assert!(Page::Rankings.decode_selection(&snapshot,1).unwrap().note.contains("内置快照"));
        assert!(Page::Rankings.decode_selection(&snapshot,2).is_err());
        assert!(Page::Compare.path("q&a",4).unwrap().contains("source=arena&board=vision"));
        assert!(Page::Compare.path("q&a",5).unwrap().ends_with("q=q%26a"));
        let doc=json!({"source":"arena","board":"document","items":[]});
        assert!(Page::Compare.decode_selection(&doc,4).is_err());
        assert!(Page::Compare.decode_selection(&doc,5).unwrap().note.contains("暂无匹配"));
    }
    #[test] fn briefings_are_newest_first_with_optional_summary() {
        let data=json!({"items":[{"id":"old","title":"Old","published_at":"2026-12-19"},
            {"id":"new","title":"New","published_at":"2026-12-20","summary":"Intro","sections":[{"heading":"Subject","paragraphs":["Body"]}]}]});
        let reading=Page::Briefings.decode(&data).unwrap();
        assert_eq!(reading.rows[0].id,"new");
        assert_eq!(reading.rows[0].detail,"Intro\n\n\u{2063}Subject\n\nBody");
        assert!(Page::Briefings.decode(&json!({"source":"empty","items":[]})).unwrap().note.contains("暂无每日要闻缓存"));
    }
    #[test] fn compare_reads_catalog_units_and_rejects_non_numeric_measurements() {
        let listing=Page::Compare.decode_selection(&json!({"source":"aa","dimensions":[
            {"key":"code","label":"代码","unit":"%"},{"key":"untyped","label":"无单位"}],
            "items":[{"name":"A","price_in":0,"price_out":null,"speed":"broken",
            "open_weights":false,"cap":{"code":0,"untyped":40}}]}),0).unwrap();
        let m=&listing.rows[0].metrics;
        assert_eq!(m.iter().map(|v| (v.key.as_str(),v.unit.as_str(),v.value.as_str(),v.preference)).collect::<Vec<_>>(),
            [("price_in","USD / 1M","0",-1),("cap:code","%","0",1),("open_weights","","否",0)]);
        assert!(Page::Compare.decode_selection(&json!({"source":"arena","board":"text","items":[{"name":"B","price_in":0}]}),1).unwrap().rows[0].metrics.is_empty());
    }
    #[test] fn ranking_keeps_source_values_and_never_guesses_a_rank() {
        let view=json!({"category":"aa_index","data":{"items":[{"model":"Shown third","rank":"3","elo":1201},{"model":"No rank","score":9999},{"model":"Known rank","rank":1,"score":0},{"model":"Invalid rank","rank":-3}]}});
        let items=Page::Rankings.decode_selection(&view,0).unwrap().rows;
        assert_eq!(items.iter().map(|r|r.rank).collect::<Vec<_>>(),[3,0,1,0]);
        assert_eq!(items[0].tag,"1201"); assert_eq!(items[2].tag,"0"); assert!(items[3].tag.is_empty());
    }
    #[test] fn rankings_only_mark_explicit_aa_open_weights() {
        let items=json!([{"model":"yes","license":"开源"},{"model":"missing"},{"model":"unknown","license":"other"},
            {"model":"closed","license":"闭源"},{"model":"typed","open_weights":true},
            {"model":"contradiction","open_weights":false,"license":"开源"},{"model":"malformed","open_weights":"true"}]);
        let data=json!({"category":"aa_index","data":{"items":items}});
        let entries=Page::Rankings.decode_selection(&data,0).unwrap().rows;
        assert_eq!(entries.iter().filter(|r|!r.metrics.is_empty()).map(|r|r.title.as_str()).collect::<Vec<_>>(),["yes","typed"]);
        let arena=json!({"category":"arena","data":{"items":items}});
        assert!(Page::Rankings.decode_selection(&arena,1).unwrap().rows.iter().all(|r|r.metrics.is_empty()));
    }
    #[test] fn disk_capacity_distinguishes_unknown_from_zero() {
        let drives=Page::Drives.decode(&json!({"drives":[{"drive":"D:"},{"root":"E:\\"}]})).unwrap();
        assert_eq!(drives.rows[0].id,"D:\\");
        assert_eq!(drives.rows[1].id,"E:\\");
        assert_eq!(free_percent(Some(0),Some(10)),Some(0));
        assert_eq!(free_percent(Some(u64::MAX),Some(u64::MAX)),Some(100));
        assert_eq!(free_percent(Some(1),Some(0)),None);
        assert_eq!(free_percent(Some(101),Some(100)),None);
        assert_eq!(free_percent(None,Some(100)),None);
    }
    #[test] fn clipboard_search_can_reach_the_stored_tail() {
        let content="词".repeat(18_000)+"tail keyword";
        let got=Page::Clipboard.decode(&json!({"items":[{"id":9,"text":content,"chars":18012,"truncated":true}]})).unwrap();
        assert_eq!(got.rows[0].tag,"已截断");
        assert!(clipboard_text_matches(&got.rows[0].title,&got.rows[0].detail,"tail keyword"));
    }
    #[test] fn clipboard_filter_is_local_and_nodes_only_show_cached_fields(){
        let c=Page::Clipboard.decode(&json!({"items":[{"id":1,"text":"Alpha"},{"id":2,"text":"Beta"}]})).unwrap();
        assert_eq!(c.note,"监听状态未知");
        let ids:Vec<_>=c.rows.iter().filter(|r|clipboard_text_matches(&r.title,&r.detail,"beta")).map(|r|r.id.as_str()).collect();
        assert_eq!(ids,["2"]);
        assert_eq!(Page::Clipboard.decode(&json!({"enabled":false,"items":[]})).unwrap().note,"监听暂停");
        assert_eq!(Page::Nodes.path("测试&filter=x",0).unwrap(),"/api/clashnodes/results?filter=all&q=%E6%B5%8B%E8%AF%95%26filter%3Dx");
        let node=Page::Nodes.decode(&json!({"items":[{"display_name":"example","country":"JP","delay_ms":45,"ip":"hidden"}]})).unwrap();
        assert!(node.rows[0].detail.contains("45 ms"));
        assert!(!format!("{node:?}").contains("hidden"));
        assert_eq!(Page::from_id(15,7).unwrap().path("a",7).unwrap(),"/api/clashnodes/results?filter=mismatch&q=a");
        let history=Page::from_id(15,8).unwrap();
        assert_eq!(history.path("a",8).unwrap(),"/api/clashnodes/history?limit=30");
        let got=history.decode(&json!({"rounds":[
            {"scanned_at":"2026-12-19T09:00:00-05:00","node_count":0,"trigger":"scan","counts":{"classification":{"合格":0}}},
            {"scanned_at":"2026-12-20T09:00:00+09:00","node_count":3,"trigger":"scan_stopped","counts":{"classification":{"合格":2,"观察":0},"ip":"hidden"}},
            {"scanned_at":"2026-02-30T09:00:00+09:00","file":"not-for-display","trigger":"hidden"}
        ]})).unwrap();
        assert_eq!(got.rows.iter().map(|r|r.title.as_str()).collect::<Vec<_>>(),
            ["2026-12-20","09:00:00+09:00","2026-12-19","09:00:00-05:00","日期未记录","快照时间未记录"]);
        assert_eq!(got.rows[1].subtitle,"本轮中止");
        assert_eq!(got.rows[3].tag,"节点 0");
        assert!(got.rows[1].detail.contains("观察：0") && got.rows[1].detail.contains("不合格：—"));
        assert!(!format!("{got:?}").contains("hidden")&&!format!("{got:?}").contains("not-for-display"));
        assert!(history.decode(&json!({"rounds":[]})).unwrap().rows.is_empty());
        assert!(history.decode(&json!({"rounds":null})).is_err());
    }
    #[test] fn settings_subviews_have_read_only_contracts() {
        let hot=Page::from_id(9,1).unwrap();
        assert_eq!(hot.path("",1).unwrap(),"/api/hotkeys");
        let got=hot.decode(&json!({"ok":true,"hotkeys":{"zh":"ctrl+q","irrelevant":"excluded"}})).unwrap();
        assert_eq!(got.rows.len(),4);
        assert_eq!(got.rows[0].tag,"ctrl+q");
        assert_eq!(got.rows[0].subtitle,"未报告");
        assert!(!format!("{got:?}").contains("excluded"));
        let modules=Page::from_id(9,2).unwrap();
        assert_eq!(modules.path("",2).unwrap(),"/api/modules/state");
        let got=modules.decode(&json!({"ok":true,"modules":[{"id":"core","name":"core","installed":true,"core":true,"dataFiles":["excluded"]},{"name":"missing","installed":false,"core":false}]})).unwrap();
        assert_eq!(got.rows[0].tag,"内置");
        assert_eq!(got.rows[1].tag,"未安装");
        assert!(!format!("{got:?}").contains("excluded"));
        assert!(modules.decode(&json!({"ok":false,"modules":[]})).is_err());
    }
    #[test] fn hotkey_registration_distinguishes_disabled_or_missing_capture(){
        let got=Page::Hotkeys.decode(&json!({"ok":true,"hotkeys":{"zh":"ctrl+q","en":"ctrl+j"},"captured":true,
            "status":{"zh":true,"en":false,"ocr":"true","clip":null,"private":true}})).unwrap();
        assert_eq!(got.rows.iter().map(|r|r.subtitle.as_str()).collect::<Vec<_>>(),["已注册","未注册","未报告","未报告"]);
        let missing=Page::Hotkeys.decode(&json!({"ok":true,"hotkeys":{},"captured":false,"status":{"zh":true}})).unwrap();
        assert_eq!(missing.rows[0].subtitle,"未报告");
        assert!(!format!("{got:?}").contains("private"));
    }
    #[test] fn mutation_is_explicit_and_translation_never_falls_to_cloud(){
        assert_eq!(copy_request("3").unwrap(),json!({"action":"copy","id":3}));
        assert!(copy_request("0").is_err());
        assert_eq!(translation(" example ",1).unwrap(),json!({"text":"example","to":"en","engine":"local"}));
        assert!(translation(&"中".repeat(5001),0).is_err());
        let en=json!("en");
        assert!(translation_result(&json!({"engine":"cloud","to":"en","translation":"not allowed"}),&en).is_err());
        assert!(translation_result(&json!({"engine":"local","to":"zh","translation":"wrong target"}),&en).is_err());
        assert!(translation_result(&json!({"engine":"local","translation":"no target"}),&en).is_err());
        assert!(translation_result(&json!({"engine":"local","to":"en","translation":"   "}),&en).is_err());
        assert_eq!(translation_result(&json!({"engine":"local","to":"en","translation":"translated"}),&en).unwrap(),"translated");
    }
}
