//! A coalescing local inbox. An event is acknowledged only after publishing the
//! excerpt. A newer event arriving during import always owns the next pass.
use super::*;
use rusqlite::OptionalExtension;
use crate::config::{sha256_hex, try_acquire_named_lock, vault_state_dir};
use serde_json::json;
type Res<T> = Result<T, String>;
pub(crate) mod history;

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    agent: String,
    sid: String,
    file: PathBuf,
    cwd: String,
    event: String,
    #[serde(default)]
    stop_version:Option<String>,
    generation: String,
    permission: String,
    attempt: u32,
    after: i64,
    #[serde(default)]
    observed: Option<(u64, u128)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    waiting: Option<Waiting>,
    #[serde(default)]
    reflection: Reflection,
    #[serde(default)]
    revision: String,
    #[serde(default)]
    prompt_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_stamp: Option<(u64, u128)>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    indexing:Option<IndexTicket>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    interrupted:Option<Progress>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    origin:Option<String>,
    #[serde(default,skip_serializing_if="BTreeMap::is_empty")]
    catchup:BTreeMap<String,history::Target>,
}

#[derive(Clone,Serialize,Deserialize)]
struct Progress {
    at:String,
    goal_hash:String,
    observed_actions:usize,
    results:Vec<Exit>,
}
#[derive(Clone,Serialize,Deserialize)]
struct Exit {line:usize,operation:String,exit:i32}

impl Progress {
    fn from_tail(t:&RawTurn)->Self{
        Self{
            at:t.ts.clone(),goal_hash:turn_identity(t),observed_actions:t.actions.len(),
            results:t.outcomes.iter().map(|r|Exit{line:r.line,operation:r.operation.clone(),exit:r.exit}).collect(),
        }
    }
}

#[derive(Clone,Serialize,Deserialize)]
struct IndexTicket {
    files:BTreeMap<String,(usize,String)>,
    state:Value,
    ready:bool,
    settled:bool,
    review:bool,
}
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Waiting {
    Source,
    Snapshot,
}
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reflection {
    Off,
    // Legacy jobs have no per-source grant. Keep local processing without granting model access.
    #[default]
    Local,
    Model,
}
fn limit(st: &ImportState, agent: &str) -> Reflection {
    match session_reflect_mode(st.allows_model() && !st.local_only(agent)) {
        DistillMode::Off => Reflection::Off,
        DistillMode::LocalOnly => Reflection::Local,
        _ => Reflection::Model,
    }
}
// A later prompt in the same transcript still contains earlier turns. Persist
// explicit local restrictions independently of the short-lived job and source.
fn ceiling(v: &Path, agent: &str, sid: &str) -> Reflection {
    let id = sha256_hex(format!("{agent}/{sid}").as_bytes());
    match fs::read(dir(v).join(format!("{id}.limit"))) {
        Ok(raw) => serde_json::from_slice(&raw).unwrap_or(Reflection::Off),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Reflection::Model,
        Err(_) => Reflection::Off,
    }
}
pub(super) fn restricted(v: &Path, s: &RawSession) -> bool {
    ceiling(v, &s.agent, &s.session_id) != Reflection::Model
}
pub(crate) fn generation(st: &ImportState) -> String {
    sha256_hex(format!("{}|{}|{}", st.at, st.queue_id, st.history_scope).as_bytes())
}
fn dir(v: &Path) -> PathBuf {
    vault_state_dir(v).join("live")
}
fn save(p: &Path, j: &Job) -> Res<()> {
    write_verified(p, &serde_json::to_vec(j).map_err(|e| e.to_string())?)
}
fn permitted(st: &ImportState, v: &Path, agent: &str, cwd: &str) -> bool {
    st.consent
        && st.applies_to(v)
        && st.includes(agent)
        && !capture_disabled_by_env()
        && !is_eval_or_temp_cwd(cwd)
        && !matches_exclusion(cwd, &st.exclude_roots)
}

// Keep the migration/deletion barrier across all workers, but only serialize
// generation comparisons and file changes for a single session.
fn event_guard(id:&str)->Res<(crate::config::FileGuard,crate::config::FileGuard)>{
    let all=crate::config::shared_lock("live-events").map_err(|e|e.to_string())?;
    let one=acquire_named_lock(&format!("event-{id}")).map_err(|e|e.to_string())?;
    Ok((all,one))
}
pub(crate) fn enqueue(
    v: &Path,
    agent: &str,
    sid: &str,
    file: &str,
    cwd: &str,
    event: &str,
    prompt: &str,
) -> Res<Option<String>> {
    let st = read_import_state()?;
    if !permitted(&st, v, agent, cwd)
        || sid.is_empty()
        || crate::capture::session_opt_out_status(agent,sid)?
        || sid.len() > 128
        || !sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Ok(None);
    }
    if agent == "codex" && !file.is_empty() && is_codex_child_transcript(Path::new(file), sid) {
        return Ok(None);
    }
    if agent == "antigravity"
        && matches!(agy_file_for_sid(sid), Err(ref e) if e == UNSAFE_TRANSCRIPT)
    {
        return Ok(None);
    }
    let root = dir(v);
    let mut create = fs::DirBuilder::new();
    create.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        create.mode(0o700);
    }
    create.create(&root).map_err(|e| e.to_string())?;
    if root.is_symlink() {
        return Err("unsafe live queue".into());
    }
    let id = sha256_hex(format!("{agent}/{sid}").as_bytes());
    let _policy=privacy::policy_reader()?;
    let _guard=event_guard(&id)?;
    if read_import_state()?!=st || crate::capture::session_opt_out_status(agent,sid)? {return Ok(None);}
    let path = root.join(format!("{id}.json"));
    let mut job = Job {
        indexing:None,
        interrupted:None,
        origin:None,
        catchup:BTreeMap::new(),
        prompt_hash: if prompt.is_empty() {
            String::new()
        } else {
            prompt_hash(prompt)
        },
        prompt_stamp: None,
        agent: agent.into(),
        sid: sid.into(),
        file: file.into(),
        cwd: cwd.into(),
        event: event.into(),
        stop_version:None,
        generation: format!(
            "{}-{}",
            Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            std::process::id()
        ),
        permission: generation(&st),
        attempt: 0,
        after: 0,
        observed: None,
        waiting: None,
        reflection: limit(&st, agent),
        revision: String::new(),
    };
    if job.agent == "antigravity" && !job.prompt_hash.is_empty() {
        job.prompt_stamp = stamp(&job).ok().flatten();
    }
    if path.exists() {
        let prev = read(&path)?;
        if prev.permission == job.permission {
            job.reflection = job.reflection.min(prev.reflection);
            if job.prompt_hash.is_empty() {
                job.prompt_hash = prev.prompt_hash;
                job.prompt_stamp = prev.prompt_stamp;
            }
            if prev.event == "end" && event != "prompt" {
                job.event = prev.event;
            }
            if job.file.as_os_str().is_empty() {
                job.file = prev.file;
            }
        }
    }
    if path.with_extension("source").exists() {
        let src = read(&path.with_extension("source"))?;
        if src.permission == job.permission {
            job.reflection = job.reflection.min(src.reflection);
        }
    }
    let prior = ceiling(v, agent, sid);
    job.reflection = job.reflection.min(prior);
    if job.reflection < prior && st.allows_model() {
        write_verified(
            &path.with_extension("limit"),
            serde_json::to_string(&job.reflection)
                .map_err(|e| e.to_string())?
                .as_bytes(),
        )?;
    }
    if !job.cwd.is_empty() && !crate::capture::session_opted_out(agent, sid) {
        job.origin=history::hook_origin(&job);
        if job.agent=="antigravity" && matches!(event,"stop"|"end"){
            job.stop_version=history::source_version(&job);
        }
        if event!="prompt" {
            if let Ok(prior)=read(&path.with_extension("source")){
                if job.prompt_hash.is_empty() && prior.permission==job.permission {
                    job.prompt_hash=prior.prompt_hash;
                    job.prompt_stamp=prior.prompt_stamp;
                }
            }
        }
        if event=="prompt"||job.origin.is_some(){save(&path.with_extension("source"), &job)?;}
    }
    // Persist only host registration in .source. Pending lookup bounds belong to the work queue.
    if job.origin.is_some() && job.reflection==Reflection::Model{
        for prev in [path.clone(),path.with_extension("reflect")] {
            if prev.try_exists().map_err(|e|e.to_string())? {history::merge(&mut job,&read(&prev)?);}
        }
    }
    save(&path, &job)?;
    Ok(Some(id))
}
fn read(p: &Path) -> Res<Job> {
    if p.is_symlink() || fs::metadata(p).map_err(|e| e.to_string())?.len() > 1024*1024 {
        return Err("unsafe event".into());
    }
    serde_json::from_slice(&fs::read(p).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

const UNSAFE_TRANSCRIPT: &str = "unsafe transcript";

fn agy_file_for_sid(sid: &str) -> Res<Option<PathBuf>> {
    let roots = match env::var("LMEMORY_ANTIGRAVITY_BRAIN") {
        Ok(p) if !p.is_empty() => vec![expand_tilde(&p)],
        Ok(_) => vec![],
        Err(_) => vec![
            home_dir().join(".gemini/antigravity/brain"),
            home_dir().join(".gemini/antigravity-cli/brain"),
        ],
    };
    for r in roots {
        let logs = r.join(sid).join(".system_generated/logs");
        for name in ["transcript_full.jsonl", "transcript.jsonl"] {
            let p = logs.join(name);
            if !p.try_exists().map_err(|e| e.to_string())? {
                continue;
            }
            let file = p.canonicalize().map_err(|e| e.to_string())?;
            if !file.is_file()
                || !file.starts_with(r.canonicalize().map_err(|e| e.to_string())?.join(sid))
            {
                return Err(UNSAFE_TRANSCRIPT.into());
            }
            return Ok(Some(p));
        }
    }
    Ok(None)
}

fn agy_file(j: &Job) -> Res<Option<PathBuf>> {
    agy_file_for_sid(&j.sid)
}
fn snapshot(j: &Job) -> Res<Option<(RawSession, bool, Option<Vec<RawTurn>>)>> {
    let mut s = match j.agent.as_str() {
        "codex" => {
            let root = project_root(&j.cwd);
            if !eligible_codex_file(&j.file, &j.sid, &root)? {
                return Ok(None);
            }
            let (s, settled, all) =
                read_codex_turns(&j.file, true).ok_or("transcript not settled")?;
            return Ok(Some((s, settled, Some(all))));
        }
        "antigravity" => {
            let file = agy_file(j)?.ok_or("waiting for transcript")?;
            let Some(s) = read_agy(&file,history::closed_by_hook(j), ActionFormat::Current) else {
                return Ok(None);
            };
            s
        }
        "opencode" => {
            let mut rows =
                sources::read_opencode_rows(&sources::opencode_path(), Some(&j.sid), true)?;
            let Some(s) = rows.pop() else { return Ok(None) };
            s
        }
        _ => return Ok(None),
    };
    if s.cwd.is_empty() {
        s.cwd = j.cwd.clone();
    }
    let settled = j.event != "interrupt" && s.turns.last().is_some_and(RawTurn::eligible);
    let all = s.turns.clone();
    s.turns.retain(RawTurn::eligible);
    Ok(Some((s, settled, Some(all))))
}

pub(super) fn current_review(v:&Path,s:&RawSession,generation:&str)->Res<bool>{
    let id=sha256_hex(format!("{}/{}",s.agent,s.session_id).as_bytes());
    let current=read(&dir(v).join(format!("{id}.reflect")))?;
    Ok(current.generation==generation && history::allowed(v,&current))
}

fn prompt_hash(s: &str) -> String {
    sha256_hex(
        s.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .as_bytes(),
    )
}
fn age(j: &Job) -> i64 {
    Utc::now().timestamp()
        - j.generation
            .split('-')
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_default()
            / 1_000_000_000
}
fn stamp(j: &Job) -> Res<Option<(u64, u128)>> {
    if j.agent == "opencode" {
        return Ok(None);
    }
    let actual = if j.agent == "antigravity" {
        let Some(file) = agy_file(j)? else { return Ok(None) };
        file
    } else {
        j.file.clone()
    };
    // A full transcript may replace a short one with the same size and timestamp.
    let full = actual
        .file_name()
        .is_some_and(|n| n == "transcript_full.jsonl");
    let meta = match fs::metadata(actual) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    Ok(Some((
        meta.len().saturating_mul(2) + u64::from(full),
        meta.modified()
            .map_err(|e| e.to_string())?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos(),
    )))
}
fn process(v: &Path, j: &mut Job, receipt: &Path, reviewing: bool) -> Res<bool> {
    let st = read_import_state()?;
    if j.permission != generation(&st) || !permitted(&st, v, &j.agent, &j.cwd) {
        return Ok(true);
    }
    if crate::capture::session_opt_out_status(&j.agent,&j.sid)? {return Ok(true);}
    if !history::allowed(v,j){
        if j.event=="lookup" {return Ok(true);}
        j.catchup.clear();
    }
    if !reviewing && j.indexing.is_some() {
        return confirm_index(v,j,receipt,None);
    }
    if j.observed.is_none() && matches!(j.agent.as_str(), "codex" | "antigravity") {
        j.waiting = Some(Waiting::Source);
        return Ok(false);
    }
    let source=if reviewing && j.reflection==Reflection::Model {
        let file=match j.agent.as_str() {
            "antigravity"=>agy_file(j)?.ok_or("missing source")?,
            "opencode"=>sources::opencode_path(),
            _=>j.file.clone(),
        };
        Some(admission::Source::capture(&file)?)
    }else{None};
    let Some((mut s, settled, mut recovery)) = snapshot(j)? else {
        return Ok(j.agent == "codex" || j.event == "interrupt" || age(j) > 120);
    };
    if s.session_id != j.sid
        || s.cwd.is_empty()
        || !Path::new(&s.cwd).is_absolute()
        || is_excluded_eval_session(&s)
        || !permitted(&st, v, &j.agent, &s.cwd)
        || (!j.cwd.is_empty() && project_root(&s.cwd) != project_root(&j.cwd))
    {
        return Ok(true);
    }
    if s.marker==CaptureMark::Skip{return Ok(true);}
    if s.marker==CaptureMark::User {
        let marker=privacy::request(v,&s.agent,&s.session_id,&s.cwd,"user_marker")?;
        privacy::resume(v,&marker)?;
        return Ok(true);
    }
    if let Some(at) = st.since_for(&s.agent)? {
        let permitted_turn=|t:&RawTurn|DateTime::parse_from_rfc3339(&t.ts).is_ok_and(|dt|dt>=at);
        s.turns.retain(permitted_turn);
        if let Some(all)=recovery.as_mut(){all.retain(permitted_turn);}
    }
    if !reviewing {
        j.interrupted=recovery.as_ref().and_then(|turns|turns.last()).filter(|t|!t.eligible())
            .map(Progress::from_tail);
    }
    let mut through=BTreeMap::new();
    let version=if j.catchup.is_empty(){None}else{history::source_version(j)};
    j.catchup.retain(|key,target|{
        if version.as_ref()!=Some(&target.version){return false;}
        let Ok(day)=NaiveDate::parse_from_str(&target.day,"%Y-%m-%d") else{return false};
        let Some(t)=target.through.checked_sub(1).and_then(|n|s.turns.iter().filter(|t|t.day==day).nth(n)) else{return false};
        if *key!=target.day || history::proof(t)!=target.proof{return false;}
        through.insert(day,target.through);
        true
    });
    if j.event=="lookup" && through.is_empty(){return Ok(true);}
    let settled = settled
        && (j.prompt_hash.is_empty() || j.event == "lookup"
            || s.turns
                .last()
                .is_some_and(|t| prompt_hash(&t.ask) == j.prompt_hash)
            || j.agent == "codex"
                && j.event != "prompt"
                && s.turns.iter().any(|t| prompt_hash(&t.ask) == j.prompt_hash)
            || j.agent == "antigravity"
                && j.event != "prompt"
                && j.prompt_stamp
                    .is_none_or(|ps| j.observed.is_some_and(|obs| obs.0 > ps.0))
                && (s.turns.iter().any(|t| prompt_hash(&t.ask) == j.prompt_hash)
                    || recovery.as_deref().is_some_and(|turns| {
                        turns.iter().any(|t| prompt_hash(&t.ask) == j.prompt_hash)
                    })));
    if s.turns.is_empty() && !s.marker.blocked() && recovery.as_ref().is_none_or(|r|r.is_empty()) {
        if !settled {j.waiting=Some(Waiting::Snapshot);return Ok(false);}
        return Ok(true);
    }
    let root = project_root(&s.cwd);
    let asks = s.turns.iter().map(|t| t.ask.clone()).collect::<Vec<_>>();
    let count = s.turns.iter().map(|t| t.actions.len()).sum();
    let result_path = receipt.with_extension("reflected");
    let throttle = if result_path.try_exists().map_err(|e| e.to_string())? {
        result_path.as_path()
    } else {
        receipt
    };
    let (due, turns, actions) = crate::capture::should_reflect_from_asks(throttle, &asks, count);
    let metadata = |p: &Path| -> Res<Value> {
        match fs::read(p) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
            Err(e) => Err(e.to_string()),
        }
    };
    let prev = metadata(throttle)?;
    let reviewed = prev["last_reflect_turns"].as_u64().unwrap_or_default() as usize;
    let important = s.turns.iter().skip(reviewed).any(|t| {
        let text = t.answer.to_lowercase();
        t.actions.len() >= 2
            && [
                "verified",
                "passed",
                "confirmed",
                "验证通过",
                "回读",
                "已连通",
                "已上线",
                "验收通过",
                "已完成",
            ]
            .iter()
            .any(|k| text.contains(k))
    });
    let mut progress = ImportProgress {
        live: true,
        grant:Some(st.clone()),
        live_generation:reviewing.then(||j.generation.clone()),
        sources:source.into_iter().collect(),
        recovery,
        exclusions: st.exclude_roots.clone(),
        limit: usize::MAX,
        ..Default::default()
    };
    let mut state = json!({"agent":j.agent,"permission":j.permission,"at":Utc::now().to_rfc3339(),"event":j.event,
       "last_reflect_turns":reviewed,"last_reflect_actions":prev["last_reflect_actions"].as_u64().unwrap_or_default(),
       "last_reflect_epoch":prev["last_reflect_epoch"].as_i64().unwrap_or_default()});
    let check = || -> Res<bool> {
        let now = read_import_state()?;
        Ok(generation(&now) == j.permission
            && permitted(&now, v, &j.agent, &root)
            && now.local_only(&j.agent) == st.local_only(&j.agent)
            && now.distill == st.distill)
    };
    let review = receipt.with_extension("reflect");
    let mode = match j
        .reflection
        .min(limit(&st, &s.agent))
        .min(ceiling(v, &s.agent, &s.session_id))
    {
        Reflection::Off => DistillMode::Off,
        Reflection::Local => DistillMode::LocalOnly,
        Reflection::Model => DistillMode::LlmOrLocal,
    };
    let ordinary=j.event!="lookup" && (due || important || j.event=="end" && turns>reviewed);
    let should_review=mode!=DistillMode::Off && (ordinary||!through.is_empty());
    if !ordinary && !through.is_empty(){
        s.turns.retain(|t|through.contains_key(&t.day));
        progress.through=through;
    }
    if !reviewing {
        let last = metadata(receipt)?;
        // Local publication uses the per-day writer lock and can proceed during other sessions' inference.
        if !check()? {
            return Ok(true);
        }
        let (pages, _, _, _, _) = import_parsed_session(
            v,
            s.clone(),
            Some(&root),
            DistillMode::Off,
            None,
            None,
            false,
            false,
            &mut progress,
        )?;
        if progress.preserved != 0 {
            j.waiting = Some(Waiting::Snapshot);
            return Ok(false);
        }
        if !s.marker.blocked() && progress.days.is_empty() {
            j.waiting = Some(Waiting::Snapshot);
            return Ok(false);
        }
        if !check()? { return Ok(true); }
        state["days"] = json!(progress.days);
        state["pages_written"] = json!(pages);
        state["turns"] = json!(turns);
        state["generation"] = json!(j.generation);
        if !settled {state["tail"]=json!(if j.event=="interrupt"{"interrupted"}else{"waiting_for_final"});}
        if !result_path.exists() && last["status"] == "unknown" {
            write_verified(&result_path, last.to_string().as_bytes())?;
        }
        let ready=settled || j.event=="prompt" || !j.catchup.is_empty();
        j.reflection=j.reflection.min(limit(&st,&s.agent));
        j.revision=queue::revision(&s,&s.turns);
        j.indexing=Some(IndexTicket{
            files:progress.index_checks.iter().map(|(p,n,h)|(queue::source_id(p),(*n,h.clone()))).collect(),
            state,ready,settled,review:ready&&should_review
        });
        {
            let _event=event_guard(receipt.file_stem().and_then(|s|s.to_str()).ok_or("invalid receipt name")?)?;
            let pending=receipt.with_extension("json");
            if !pending.exists() || read(&pending)?.generation!=j.generation {return Ok(true);}
            save(&pending,j)?;
        }
        return confirm_index(v,j,receipt,Some(&progress.index_checks));
    }
    // A worker may not send content appended after its own capture permission.
    if s.marker.blocked() || !should_review || j.revision != queue::revision(&s, &s.turns) {
        return Ok(true);
    }
    {
        let Some(_import) = try_acquire_named_lock("import").map_err(|e| e.to_string())? else {
            return Ok(false);
        };
        if !check()?
            || crate::capture::session_opted_out(&j.agent, &j.sid)
            || read(&review)?.generation != j.generation
        {
            return Ok(true);
        }
        drop(_import);
        state["generation"] = json!(j.generation);
        let started = Utc::now();
        state["started_at"] = json!(started.to_rfc3339());
        let submitted = metadata(receipt)?;
        if submitted["generation"] == j.generation {
            if let Some(at) = submitted["reflection_queued_at"].as_str().and_then(|s| DateTime::parse_from_rfc3339(s).ok()) {
                state["queue_ms"] = json!(started.signed_duration_since(at).num_milliseconds().max(0));
            }
        }
        state["turns"] = json!(turns);
        let evo_since = chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
        let can_notify = !restricted(v, &s) && !is_excluded_eval_session(&s);
        let result = import_parsed_session(
            v,
            s,
            Some(&root),
            mode,
            (!st.cli.is_empty()).then_some(&st.cli),
            None,
            false,
            false,
            &mut progress,
        );
        state["days"] = json!(progress.days);
        state["requests"] = json!(progress.requests);
        state["request_ms"] = json!(progress.request_ms);
        state["publish_ms"] = json!(progress.publish_ms);
        if let (Err(error), Some(revision)) = (&result, &progress.received_revision) {
            state["status"] = json!("received");
            state["model_received"] = json!(true);
            state["input_revision"] = json!(revision);
            state["finished_at"] = json!(Utc::now().to_rfc3339());
            write_verified(&result_path, state.to_string().as_bytes())?;
            eprintln!("lmemory: response received without publication: {}", redact_secrets_always(error));
            // If publication stopped a multi-day pass, recheck consent and the input
            // snapshot on the next pass before attempting any of the remaining days.
            return Ok(!progress.retry_after_receipt);
        }
        if result.as_ref().is_err_and(|e|e.starts_with("deferred:")){return Ok(false);}
        let (published, _, fail, rules, skills) = result?;
        if published>0 && !progress.index_checks.is_empty(){
            let checks=progress.index_checks;
            ensure_index(v,&j.sid,&checks)?;
            state["files"]=json!(checks.iter().map(|(p,n,h)|(queue::source_id(p),(*n,h))).collect::<BTreeMap<_,_>>());
        }
        if progress.preserved != 0 && !fail && !progress.unknown {
            j.waiting = Some(Waiting::Snapshot);
            return Ok(false);
        }
        state["rules"] = json!(rules);
        state["skills"] = json!(skills);
        if rules > 0 || skills > 0 {
            let evo_items: Vec<_> = crate::ops::recent_evolutions(v, 50, Some(&root))
                .into_iter()
                .filter(|r| matches!(r.kind.as_str(), "skill" | "guardrail") && r.ts.as_str() >= evo_since.as_str())
                .rev()
                .take(rules + skills)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            if !evo_items.is_empty() {
                state["evolutions"] = json!(evo_items);
                if crate::config::env_flag_on("LMEMORY_NOTIFY", true) && can_notify {
                    let en = zones::lang(v) == "en" && !evo_items.iter().any(|r| r.title.chars().any(crate::tokenize::is_cjk) || r.when.chars().any(crate::tokenize::is_cjk));
                    let summary = crate::ops::format_evolutions_block(&evo_items, en, false);
                    let _ = crate::nightly::desktop(&summary);
                }
            }
        }
        state["status"] = json!(if progress.unknown || progress.prior_unknown > 0 {
            "unknown"
        } else if fail {
            "retry"
        } else if mode == DistillMode::LocalOnly {
            "local"
        } else {
            "reviewed"
        });
        if ordinary && !fail && !progress.unknown && (progress.eligible > 0 || progress.completed > 0) {
            state["last_reflect_turns"] = json!(turns);
            state["last_reflect_actions"] = json!(actions);
            state["last_reflect_epoch"] = json!(Utc::now().timestamp());
        }
        state["finished_at"] = json!(Utc::now().to_rfc3339());
        write_verified(&result_path, state.to_string().as_bytes())?;
        if progress.retryable_failure {
            return Err("reflection deferred".into());
        }
    }
    if j.event == "end" && mode == DistillMode::LlmOrLocal && settled && !progress.unknown {
        resume_after_capture(v);
    }
    Ok(true)
}
fn receipt_paths(v:&Path, files:&BTreeMap<String,(usize,String)>)->Res<Vec<(PathBuf,usize,String)>>{
    let mut matches=Vec::new();
    for item in fs::read_dir(zones::path(v,FOLDER_DEFAULT)).map_err(|e|e.to_string())? {
        let p=item.map_err(|e|e.to_string())?.path();
        if let Some((count,hash))=files.get(&queue::source_id(&p)){
            matches.push((p,*count,hash.clone()));
        }
    }
    Ok(matches)
}
fn confirm_index(v:&Path,j:&mut Job,receipt:&Path,checks:Option<&[(PathBuf,usize,String)]>)->Res<bool>{
    let ticket=j.indexing.as_ref().ok_or("missing index checkpoint")?;
    let recovered;
    let checks=if let Some(checks)=checks {checks} else {
        recovered=receipt_paths(v,&ticket.files)?;
        &recovered
    };
    if checks.len()!=ticket.files.len()||checks.is_empty(){return Err("incomplete index checkpoint".into());}
    let mut state=ticket.state.clone();
    let start=std::time::Instant::now();
    let refresh=ensure_index(v,&j.sid,checks)?;
    state["index_refresh"]=json!(refresh);
    state["index_flush_ms"]=json!(start.elapsed().as_millis());
    let _policy=privacy::policy_reader()?;
    let st=read_import_state()?;
    if generation(&st)!=j.permission||!permitted(&st,v,&j.agent,&j.cwd)||crate::capture::session_opt_out_status(&j.agent,&j.sid)?{return Ok(true);}
    if stamp(j)?!=j.observed { j.indexing=None; return Ok(false); }
    let _event=event_guard(receipt.file_stem().and_then(|s|s.to_str()).ok_or("invalid receipt name")?)?;
    let pending=receipt.with_extension("json");
    if !pending.exists()||read(&pending)?.generation!=j.generation{return Ok(true);}
    let at=Utc::now();
    state["indexed_at"]=json!(at.to_rfc3339());
    state["status"]=json!("indexed");
    state["source_stamp"]=json!(j.observed);
    state["permission"]=json!(j.permission);
    state["source_version"]=json!(history::source_version(j));
    state["files"]=json!(ticket.files);
    if let Some(ns)=j.generation.split('-').next().and_then(|s|s.parse::<i64>().ok()) {
        state["index_wait_ms"]=json!((at-DateTime::from_timestamp_nanos(ns)).num_milliseconds().max(0));
    }
    if ticket.review{
        let mut next=j.clone();
        next.after=0;
        next.attempt=0;
        next.observed=None;
        next.indexing=None;
        save(&receipt.with_extension("reflect"),&next)?;
        state["reflection_queued_at"]=json!(Utc::now().to_rfc3339());
    }
    write_verified(receipt,state.to_string().as_bytes())?;
    let (ready,settled)=(ticket.ready,ticket.settled);
    j.indexing=None;
    drop(_event);
    drop(_policy);
    if ready {crate::ops::reflect::finish(v,&format!("{}:{}",j.agent,j.sid))?;}
    if !settled && j.event!="prompt" {j.waiting=Some(Waiting::Snapshot);}
    Ok(settled || j.event=="lookup")
}

fn ensure_index(v:&Path,sid:&str,checks:&[(PathBuf,usize,String)])->Res<bool>{
    let db=crate::index::cache_path(v);
    let ready=||->Res<bool>{
        if !db.try_exists().map_err(|e|e.to_string())? {return Ok(false);}
        let con=Connection::open_with_flags(&db,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e|e.to_string())?;
        let initialized:bool=con.query_row("SELECT count(*)=3 FROM sqlite_schema WHERE name IN ('turns','docs_meta','files')",[],|r|r.get(0)).map_err(|e|e.to_string())?;
        if !initialized{return Ok(false);}
        indexed(&con,v,sid,checks)
    };
    if ready()?{return Ok(false);}
    let _writer=acquire_named_lock(&format!("index-flush-{}",crate::config::vault_lock_key(v))).map_err(|e|e.to_string())?;
    if ready()?{return Ok(false);}
    let mut con=crate::index::connect(&db).map_err(|e|e.to_string())?;
    crate::index::refresh_with_embed(v,&mut con,false,false).map_err(|e|e.to_string())?;
    if !indexed(&con,v,sid,checks)?{return Err("excerpt not confirmed in index".into());}
    Ok(true)
}
fn indexed(con: &Connection, vault: &Path, sid: &str, checks:&[(PathBuf,usize,String)]) -> Res<bool> {
    let mut q = con.prepare_cached("SELECT count(t.rid) FROM docs_meta d
        JOIN files f ON f.rel=d.rel AND f.rid=d.rid LEFT JOIN turns t ON t.rid=d.rid AND t.is_digest=0
        WHERE d.rel=?1 AND d.session_id=?2 AND f.mtime_ns=?3 AND f.size=?4 GROUP BY d.rid")
        .map_err(|e| e.to_string())?;
    for (path, expected, hash) in checks {
        let rel = path.strip_prefix(vault).map_err(|e|e.to_string())?.to_string_lossy().replace('\\', "/");
        let m = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
        if !m.is_file() || sha256_hex(&fs::read(path).map_err(|e|e.to_string())?)!=*hash {return Err("changed indexed excerpt".into());}
        let ts = m.modified().map_err(|e| e.to_string())?.duration_since(std::time::UNIX_EPOCH)
            .map_err(|e|e.to_string())?.as_nanos() as i64;
        let count=q.query_row(rusqlite::params![rel,sid,ts,m.len()],|r|r.get::<_,usize>(0))
            .optional().map_err(|e|e.to_string())?;
        if count!=Some(*expected){return Ok(false);}
    }
    Ok(true)
}

fn confirm_receipt(v:&Path,sid:&str,record:&Value)->bool{
    let Ok(files)=serde_json::from_value::<BTreeMap<String,(usize,String)>>(record["files"].clone()) else{return false;};
    if files.is_empty(){return false;}
    let Ok(checks)=receipt_paths(v,&files) else{return false;};
    let Ok(con)=Connection::open_with_flags(crate::index::cache_path(v),rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY) else{return false;};
    checks.len()==files.len() && indexed(&con,v,sid,&checks).unwrap_or(false)
}
pub(crate) fn session_status(v: &Path, agent: &str, sid: &str) -> Res<Value> {
    let st = read_import_state()?;
    if !st.consent || !st.applies_to(v) || !st.includes(agent) || crate::capture::session_opt_out_status(agent,sid)? {
        return Err("session progress unavailable".into());
    }
    let path = dir(v).join(sha256_hex(format!("{agent}/{sid}").as_bytes()));
    let load = |ext:&str| -> Res<Value> {
        let p = path.with_extension(ext);
        if p.is_symlink() { return Err("unsafe progress file".into()); }
        match fs::read(p) {
            Ok(raw) => serde_json::from_slice(&raw).map_err(|e|e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::Null),
            Err(e) => Err(e.to_string()),
        }
    };
    let mut indexed = load("receipt")?;
    let mut result = load("reflected")?;
    let proof=if result["generation"]==indexed["generation"] && result["files"].is_object(){&result}else{&indexed};
    if indexed["status"]=="indexed" && (indexed["permission"]!=generation(&st) || !confirm_receipt(v,sid,proof)){
        indexed=json!({"status":"coverage_unverified"});
        result=Value::Null;
    }
    if result["permission"]!=generation(&st){result=Value::Null;}
    let mut out = json!({"status":indexed["status"], "indexed_at":indexed["indexed_at"],
        "index_wait_ms":indexed["index_wait_ms"],"last_review":result["finished_at"],
        "session_cursor":result["last_reflect_turns"], "reflection":result["status"],"tail":indexed["tail"],"index_flush_ms":indexed["index_flush_ms"]});
    for ext in ["json","reflect"] {
        if path.with_extension(ext).try_exists().map_err(|e|e.to_string())? {
            let job=read(&path.with_extension(ext))?;
            if job.permission!=generation(&st) || matches_exclusion(&job.cwd,&st.exclude_roots) {
                return Err("session progress unavailable".into());
            }
            out["waiting_secs"]=json!(age(&job).max(0));
            if ext=="json" && job.interrupted.is_some() && stamp(&job)?==job.observed{
                out["interrupted_progress"]=json!(job.interrupted);
            }
            out["waiting_for"]=json!(match job.waiting {
                Some(Waiting::Source)=>"source", Some(Waiting::Snapshot)=>"snapshot",
                None if job.attempt>0=>"retry", None if ext=="json"=>"archive", None=>"reflection",
            });
            break;
        }
    }
    let same = result["generation"].is_string() && result["generation"] == indexed["generation"];
    if same {
        for name in ["queue_ms","request_ms","requests","publish_ms"] {out[name]=result[name].clone();}
    }
    let days = if same && result["days"].as_object().is_some_and(|m| !m.is_empty()) {
        &result["days"]
    } else { &indexed["days"] };
    let en = zones::lang(v)=="en";
    out["days"] = days.clone();
    out["summary"] = json!(if let Some(rows) = days.as_object().filter(|m|!m.is_empty()) {
        rows.iter().map(|(day,row)| {
            let Some((total,covered))=row["eligible"].as_u64().zip(row["covered"].as_u64()) else {
                return format!("{day} {}", if en {"coverage unverified"} else {"覆盖待核"});
            };
            let prefix = if en {format!("{day} searchable {total}, ")} else {format!("{day} 可检索 {total} 轮，")};
            prefix + &coverage_text(en, covered as usize, total as usize, row["no_new"]==true)
        }).collect::<Vec<_>>().join("\n")
    } else if en { "coverage unverified".into() } else { "覆盖待核".into() });
    Ok(out)
}

pub(crate) fn status(v: &Path) -> Value {
    let mut counts = BTreeMap::<String, usize>::new();
    let mut latest = BTreeMap::<String, String>::new();
    let active_perm = read_import_state()
        .ok()
        .filter(|st| st.consent && st.applies_to(v))
        .map(|st| generation(&st));
    let stale_perm = |r: &Value| {
        active_perm.as_deref().is_some_and(|cur| {
            r.get("permission")
                .and_then(Value::as_str)
                .is_some_and(|p| !p.trim().is_empty() && p != cur)
        })
    };
    for e in fs::read_dir(dir(v)).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_some_and(|e| e == "candidate") {
            *counts.entry("needs_evidence".into()).or_default() += 1;
        }
        if p.extension().is_some_and(|e| e == "review") {
            *counts.entry("skill_review".into()).or_default() += 1;
        }
        if p.extension().is_some_and(|ext| ext == "reflect" || ext == "json") {
            let kind = match read(&p) {
                Err(_) => "invalid",
                Ok(Job {indexing:Some(_),..})=>"waiting_index",
                Ok(Job { waiting: Some(Waiting::Source), .. }) => "waiting_source",
                Ok(Job { waiting: Some(Waiting::Snapshot), .. }) => "waiting_snapshot",
                Ok(job) if job.attempt > 0 => "retry",
                _ if p.extension().is_some_and(|ext| ext == "reflect") => "reflection_pending",
                _ => "pending",
            };
            *counts.entry(kind.into()).or_default() += 1;
        } else if p.extension().is_some_and(|ext| ext == "reflected") {
            match fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            {
                Some(r) if r["status"] == "received" => {
                    let key = if stale_perm(&r) { "prior_received" } else { "received" };
                    *counts.entry(key.into()).or_default() += 1
                }
                Some(r) if r["status"] == "unknown" => {
                    let key = if stale_perm(&r) { "prior_unknown" } else { "unknown" };
                    *counts.entry(key.into()).or_default() += 1
                }
                None => *counts.entry("invalid".into()).or_default() += 1,
                _ => (),
            }
        } else if p.extension().is_some_and(|ext| ext == "receipt") {
            if let Some(r) = fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            {
                let reflected_covers = fs::read(p.with_extension("reflected"))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .is_some_and(|rf| !stale_perm(&rf) || stale_perm(&r));
                if r["status"] == "unknown" && !reflected_covers {
                    let key = if stale_perm(&r) { "prior_unknown" } else { "unknown" };
                    *counts.entry(key.into()).or_default() += 1;
                }
                if let (Some(a), Some(at)) = (
                    r["agent"].as_str(),
                    r["indexed_at"].as_str().or_else(|| r["at"].as_str()),
                ) {
                    let t = latest.entry(a.into()).or_default();
                    if at > t.as_str() {
                        *t = at.into()
                    }
                }
            }
        }
    }
    json!({"queue":counts,"last_capture":latest})
}
fn order(path:&Path,extension:&str)->(i64,String) {
    if path.extension().is_none_or(|s|s!=extension){return (i64::MAX,String::new());}
    read(path).map(|j|(j.generation.split('-').next().and_then(|s|s.parse().ok()).unwrap_or(0),j.generation))
        .unwrap_or_default()
}

pub(super) fn offer_turn(v:&Path)->Res<()> {
    if !dir(v).is_dir(){return Ok(());}
    let mut first=None;
    for p in fs::read_dir(dir(v)).map_err(|e|e.to_string())? {
        let path=p.map_err(|e|e.to_string())?.path();
        if path.extension().is_none_or(|s|s!="reflect"){continue;}
        let j=read(&path)?;
        if j.after>Utc::now().timestamp() || j.waiting.is_some() || j.reflection!=Reflection::Model {continue;}
        let Some(id)=path.file_stem().and_then(|s|s.to_str()) else{continue};
        let candidate=(j.generation,id.to_owned());
        if first.as_ref().is_none_or(|t|candidate<*t){first=Some(candidate);}
    }
    if let Some((_,id))=first {
        if let Err(error)=drain_stage(v,Some(&id),true){eprintln!("lmemory: deferred live review: {error}");}
    }
    Ok(())
}

pub(crate) fn drain(v: &Path, only: Option<&str>) -> Res<()> {
    let local = drain_stage(v, only, false);
    let model = drain_stage(v, only, true);
    local.and(model)
}
pub(crate) fn drain_stage(v: &Path, only: Option<&str>, reviewing: bool) -> Res<()> {
    let extension = if reviewing { "reflect" } else { "json" };
    if capture_disabled_by_env(){return Ok(());}
    let mut errors=if !reviewing&&only.is_none(){privacy::recover(v)?.0}else{0};
    if !dir(v).try_exists().map_err(|e|e.to_string())? {
        return if errors==0{Ok(())}else{Err(format!("{errors} pending removals"))};
    }
    let mut paths: Vec<_> = if let Some(id) = only {
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid live job ID".into());
        }
        vec![dir(v).join(format!("{id}.{extension}"))]
    } else {
        fs::read_dir(dir(v))
            .map_err(|e| e.to_string())?
            .map(|e| e.map(|it| it.path()))
            .collect::<std::io::Result<_>>()
            .map_err(|e| e.to_string())?
    };
    if only.is_none() {paths.sort_by_cached_key(|p|order(p,extension));}
    for p in paths {
        if reviewing && p.extension().is_some_and(|s| s == "ack") {
            let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
                if let Err(e) = queue::restore_ack(v, id) {
                    errors += 1;
                    eprintln!("lmemory: cannot restore receipt {}: {e}", &id[..12]);
                }
            }
            continue;
        }
        if p.extension().is_none_or(|s| s != extension) {
            continue;
        }
        let id = p
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or("invalid queue file")?;
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Some(_guard) = try_acquire_named_lock(&if reviewing {
            format!("review-live-{id}")
        } else {
            format!("live-{id}")
        })
        .map_err(|e| e.to_string())?
        else {
            continue;
        };
        loop {
            let mut j = match read(&p) {
                Ok(j) => j,
                Err(_) if !p.exists() => break,
                Err(e) => {
                    errors += 1;
                    eprintln!("lmemory: invalid live event {}: {e}", &id[..12]);
                    break;
                }
            };
            let deferred = j.after > Utc::now().timestamp();
            let waiting = j.waiting.take().is_some();
            if deferred && !waiting {
                break;
            }
            let result = match stamp(&j) {
                Ok(observed) => {
                    if waiting {
                        if deferred && j.observed == observed {
                            break;
                        }
                    } else if !reviewing && j.indexing.is_none() && j.event == "prompt" && observed.is_some()
                        && j.observed == observed && age(&j) < 86400
                    {
                        break;
                    }
                    if j.indexing.is_none() {j.observed = observed;}
                    process(v, &mut j, &p.with_extension("receipt"), reviewing)
                }
                Err(err) => Err(err),
            };
            let _event=event_guard(id)?;
            if !p.exists() {
                break;
            }
            if read(&p)?.generation != j.generation {
                continue;
            }
            match result {
                Ok(true) => fs::remove_file(&p).map_err(|e| e.to_string())?,
                Ok(false) if j.waiting.is_some() => {
                    // A changed source wakes immediately. Recheck unchanged stamps for edits to the excerpt.
                    j.attempt = 0;
                    j.after = Utc::now().timestamp() + 86400;
                    save(&p, &j)?;
                }
                Ok(false) => {
                    if !reviewing && (j.event == "interrupt" || age(&j) > 86400) {
                        fs::remove_file(&p).map_err(|e| e.to_string())?;
                        break;
                    }
                    j.after =
                        Utc::now().timestamp() + if age(&j) > 600 && !reviewing { 30 } else { 1 };
                    save(&p, &j)?;
                }
                Err(err) if err == UNSAFE_TRANSCRIPT && j.indexing.is_none() => {
                    fs::remove_file(&p).map_err(|e| e.to_string())?;
                    eprintln!(
                        "lmemory: {} live {}: {} (dropped)",
                        j.agent,
                        &id[..12],
                        UNSAFE_TRANSCRIPT
                    );
                }
                Err(err) => {
                    if j.indexing.is_none(){j.observed=None;}
                    j.attempt = j.attempt.saturating_add(1);
                    j.after = Utc::now().timestamp() + (1_i64 << j.attempt.min(10));
                    save(&p, &j)?;
                    errors += 1;
                    eprintln!(
                        "lmemory: {} live {}: {}",
                        j.agent,
                        &id[..12],
                        crate::redact::redact_secrets_always(&err)
                    );
                }
            }
            break;
        }
    }
    if errors > 0 {
        Err(format!("{errors} live capture failures"))
    } else {
        Ok(())
    }
}

pub(crate) fn enable_opencode(v: &Path) -> Res<()> {
    let _g = acquire_named_lock("import").map_err(|e| e.to_string())?;
    let mut st = read_import_state()?;
    if !st.consent || !st.applies_to(v) {
        return Err("existing local capture consent required".into());
    }
    if !st.includes("opencode") {
        if st.agents.is_empty() {
            st.agents = CHANNELS
                .iter()
                .filter(|a| st.includes(a))
                .map(|a| a.to_string())
                .collect();
        }
        st.extra.insert(
            "opencode_local_since".into(),
            json!(Utc::now().to_rfc3339()),
        );
        st.agents.push("opencode".into());
        save_import_state(&st)?;
    }
    println!(
        "{}",
        json!({"agent":"opencode","local_only":st.local_only("opencode"),"since":st.extra.get("opencode_local_since")})
    );
    Ok(())
}

pub(crate) fn authorize(
    v: &Path,
    root: &str,
    session: &str,
    bound: Option<&Value>,
) -> Res<(Vec<RawTurn>, Value)> {
    let (agent, sid) = session
        .split_once(':')
        .ok_or("use session from current hook")?;
    if !matches!(agent, "codex" | "opencode" | "antigravity")
        || sid.is_empty()
        || !sid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
    {
        return Err("invalid source".into());
    }
    let st = read_import_state()?;
    let id = sha256_hex(format!("{agent}/{sid}").as_bytes());
    let source: Job = if let Some(record) = bound {
        serde_json::from_value(record.clone()).map_err(|_| "invalid source metadata")?
    } else {
        read(&dir(v).join(format!("{id}.source"))).map_err(|_| "no active source")?
    };
    let age = Utc::now().timestamp()
        - source
            .generation
            .split('-')
            .next()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or_default()
            / 1_000_000_000;
    if age > 86400
        || source.permission != generation(&st)
        || !permitted(&st, v, agent, root)
        || source.sid != sid
        || source.agent != agent
        || project_root(&source.cwd) != root
        || crate::capture::session_opted_out(agent, sid)
    {
        return Err("unauthorized session".into());
    }
    let Some((s, _, _)) = snapshot(&source)? else {
        return Err("no eligible source transcript".into());
    };
    if s.session_id != sid
        || project_root(&s.cwd) != root
        || s.marker.blocked()
        || is_excluded_eval_session(&s)
    {
        return Err("source not available".into());
    }
    let since = st.since_for(agent)?;
    let permitted_turns: Vec<_> = s
        .turns
        .into_iter()
        .filter(|t| {
            since.is_none_or(|at| DateTime::parse_from_rfc3339(&t.ts).is_ok_and(|dt| dt >= at))
        })
        .collect();
    let matches: Vec<usize> = permitted_turns
        .iter()
        .enumerate()
        .filter_map(|(i, t)| (prompt_hash(&t.ask) == source.prompt_hash).then_some(i))
        .collect();
    // Repeated generic prompts are not a reliable identity. Require a unique anchor.
    let actual = if let [anchor] = matches.as_slice() {
        permitted_turns.into_iter().take(*anchor + 1).collect()
    } else {
        Vec::new()
    };
    Ok((
        actual,
        serde_json::to_value(source).map_err(|e| e.to_string())?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_separates_prior_permission_receipts_without_hiding() {
        let _g = crate::tests::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut _env = crate::tests::TestEnvGuard::new();
        let base = env::temp_dir().join(format!(
            "lmemory-live-status-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(19)
        ));
        let _ = fs::remove_dir_all(&base);
        let vault = base.join("vault");
        let state = base.join("state");
        fs::create_dir_all(&vault).unwrap();
        fs::create_dir_all(&state).unwrap();
        _env.set("LMEMORY_STATE_DIR", &state);
        _env.set("LMEMORY_CACHE_DIR", base.join("cache"));

        fs::write(
            state.join("import.json"),
            json!({
                "consent": true,
                "distill": true,
                "history_scope": crate::config::vault_lock_key(&vault),
                "queue_id": "",
                "at": "2026-12-31T07:55:10+00:00",
            })
            .to_string(),
        )
        .unwrap();
        let st = read_import_state().unwrap();
        assert!(st.consent && st.applies_to(&vault));
        let cur_perm = generation(&st);

        let qdir = dir(&vault);
        fs::create_dir_all(&qdir).unwrap();
        // 1) Stale .reflected (received) -> prior_received
        fs::write(qdir.join("1111111111111111.reflected"), json!({"status":"received","permission":"old-perm-1"}).to_string()).unwrap();
        // 2) Stale .reflected (unknown) -> prior_unknown
        fs::write(qdir.join("2222222222222222.reflected"), json!({"status":"unknown","permission":"old-perm-1"}).to_string()).unwrap();
        // 3) Stale .receipt (unknown, no .reflected) -> prior_unknown, last_capture preserved
        fs::write(qdir.join("3333333333333333.receipt"), json!({"status":"unknown","permission":"old-perm-1","agent":"opencode","at":"2026-12-21T02:33:01Z"}).to_string()).unwrap();
        // 4) Current-generation .reflected (unknown) -> unknown
        fs::write(qdir.join("4444444444444444.reflected"), json!({"status":"unknown","permission":cur_perm}).to_string()).unwrap();
        // 5) Missing/empty/whitespace permission .reflected (received) -> fail-closed in received
        fs::write(qdir.join("5555555555555555.reflected"), json!({"status":"received"}).to_string()).unwrap();
        fs::write(qdir.join("6666666666666666.reflected"), json!({"status":"received","permission":""}).to_string()).unwrap();
        fs::write(qdir.join("6667666766676667.reflected"), json!({"status":"received","permission":"   "}).to_string()).unwrap();
        // 6) Corrupt JSON .reflected -> invalid
        fs::write(qdir.join("7777777777777777.reflected"), "{bad").unwrap();
        // 7) Stale .reflected must NOT mask current-generation unknown .receipt
        fs::write(qdir.join("8888888888888888.reflected"), json!({"status":"received","permission":"old-perm-1"}).to_string()).unwrap();
        fs::write(qdir.join("8888888888888888.receipt"), json!({"status":"unknown","permission":cur_perm}).to_string()).unwrap();

        let out = status(&vault);
        assert_eq!(out["queue"]["received"].as_u64(), Some(3), "out={out}");
        assert_eq!(out["queue"]["unknown"].as_u64(), Some(2), "out={out}");
        assert_eq!(out["queue"]["prior_received"].as_u64(), Some(2), "out={out}");
        assert_eq!(out["queue"]["prior_unknown"].as_u64(), Some(2), "out={out}");
        assert_eq!(out["queue"]["invalid"].as_u64(), Some(1), "out={out}");
        assert_eq!(out["last_capture"]["opencode"].as_str(), Some("2026-12-21T02:33:01Z"), "out={out}");

        // Fail-closed states: consent=false, corrupt import.json, mismatched history_scope, missing import.json.
        let cases = [
            ("consent_false", Some(json!({"consent":false,"history_scope":crate::config::vault_lock_key(&vault),"at":"2026-12-31T07:55:10+00:00"}).to_string())),
            ("corrupt_json", Some("{not-json".to_string())),
            ("other_vault", Some(json!({"consent":true,"history_scope":"other-vault-scope","at":"2026-12-31T07:55:10+00:00"}).to_string())),
            ("missing", None),
        ];
        for (label, content) in cases {
            match content {
                Some(raw) => fs::write(state.join("import.json"), raw).unwrap(),
                None => { let _ = fs::remove_file(state.join("import.json")); }
            }
            let fc = status(&vault);
            assert_eq!(fc["queue"]["received"].as_u64(), Some(5), "case={label} fc={fc}");
            assert_eq!(fc["queue"]["unknown"].as_u64(), Some(3), "case={label} fc={fc}");
            assert!(fc["queue"].get("prior_received").is_none(), "case={label} fc={fc}");
            assert!(fc["queue"].get("prior_unknown").is_none(), "case={label} fc={fc}");
            assert_eq!(fc["queue"]["invalid"].as_u64(), Some(1), "case={label} fc={fc}");
        }

        let _ = fs::remove_dir_all(&base);
    }
}
