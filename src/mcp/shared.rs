//! Private to the supervised stdio process. A successful drain is a lease:
//! neither queue can start another pass between the idle check and shutdown.
use super::*;
use std::sync::Arc;

const LEASE: Duration = Duration::from_secs(30);

pub(super) struct Worker {
    // A lane holds its mutex through publication of the last receipt.
    // None permanently closes the lane when the supervisor closes stdin.
    lanes: Arc<[Mutex<Option<Instant>>; 3]>,
    until: Instant,
}

impl Worker {
    pub(super) fn start(vault: Option<&Path>) -> Self {
        let now = Instant::now();
        let lanes = Arc::new([Mutex::new(Some(now)), Mutex::new(Some(now)), Mutex::new(Some(now))]);
        if let Some(v) = vault.filter(|_| !crate::import::capture_disabled_by_env()) {
            for index in 0..2 {
                let vault = v.to_path_buf();
                let lanes = Arc::clone(&lanes);
                std::thread::spawn(move || loop {
                    let permit = lanes[index].lock().expect("shared worker lane");
                    let Some(until) = *permit else { return };
                    if Instant::now() >= until {
                        if let Err(e) = crate::import::live::drain_stage(&vault, None, index == 1) {
                            eprintln!("lmemory: live recovery: {e}");
                        }
                    }
                    drop(permit);
                    std::thread::sleep(Duration::from_secs(if index == 0 { 1 } else { 5 }));
                });
            }
            let vault = v.to_path_buf();
            let lanes = Arc::clone(&lanes);
            std::thread::spawn(move || loop {
                let permit = lanes[2].lock().expect("shared worker lane");
                let Some(until) = *permit else { return };
                let mut sleep_secs = 30;
                if Instant::now() >= until
                    && crate::config::raw_history_enabled(&vault)
                    && !crate::config::strict_mode(&vault)
                    && !crate::config::no_query_log()
                    && !crate::import::capture_disabled_by_env()
                {
                    // Holds only transcripts-sync.lock; never nests vault/import/capture-policy locks.
                    match crate::transcripts::sync_bounded(Some(Duration::from_secs(2)), false, None) {
                        Ok(report) if report.incomplete => sleep_secs = 2,
                        Ok(_) => {}
                        Err(e) => eprintln!("lmemory: transcript sync: {e}"),
                    }
                }
                drop(permit);
                std::thread::sleep(Duration::from_secs(sleep_secs));
            });
        }
        Self { lanes, until: now }
    }

    pub(super) fn control(&mut self, frame: &Value) -> Option<Value> {
        let method = frame.get("method").and_then(Value::as_str);
        if !matches!(method, Some("lmemory/bridgeStatus" | "lmemory/drain")) {
            if Instant::now() >= self.until {
                return None;
            }
            let reject = |request: &Value| {
                json!({"jsonrpc":"2.0","id":request["id"],
                "error":{"code":-32002,"message":"Lmemory restarting; request not submitted"}})
            };
            return Some(match frame.as_array() {
                Some(batch) => Value::Array(
                    batch
                        .iter()
                        .filter(|f| f.get("id").is_some())
                        .map(reject)
                        .collect(),
                ),
                None => reject(frame),
            });
        }
        let mut capture = self.lanes[0].try_lock();
        let mut review = self.lanes[1].try_lock();
        let mut transcripts = self.lanes[2].try_lock();
        let now = Instant::now();
        let mut acquired = false;
        if method == Some("lmemory/drain") && now >= self.until {
            if let (Ok(a), Ok(b), Ok(c)) = (&mut capture, &mut review, &mut transcripts) {
                self.until = now + LEASE;
                **a = Some(self.until);
                **b = Some(self.until);
                **c = Some(self.until);
                acquired = true;
            }
        }
        let remaining = self.until.saturating_duration_since(now).as_millis();
        Some(json!({"id":frame["id"],"result":{
            "drain_version":1,"pid":std::process::id(),"protocols":PROTOCOLS,
            "capture_busy":capture.is_err(),"reflection_busy":review.is_err(),
            "transcripts_busy":transcripts.is_err(),
            "busy":capture.is_err() || review.is_err() || transcripts.is_err() || (method==Some("lmemory/drain") && !acquired),
            "draining":now<self.until,"acquired":acquired,"remaining_ms":remaining
        }}))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        for lane in self.lanes.iter() {
            *lane.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_reports_transcripts_busy_and_leases_all_three_lanes() {
        let mut worker = Worker::start(None);
        let lanes = Arc::clone(&worker.lanes);
        let held = lanes[2].lock().unwrap();

        let status = worker
            .control(&json!({"id": 1, "method": "lmemory/bridgeStatus"}))
            .unwrap();
        assert_eq!(status["result"]["transcripts_busy"], json!(true));
        assert_eq!(status["result"]["busy"], json!(true));
        assert_eq!(status["result"]["capture_busy"], json!(false));
        assert_eq!(status["result"]["reflection_busy"], json!(false));

        let blocked_drain = worker
            .control(&json!({"id": 2, "method": "lmemory/drain"}))
            .unwrap();
        assert_eq!(blocked_drain["result"]["transcripts_busy"], json!(true));
        assert_eq!(blocked_drain["result"]["busy"], json!(true));
        assert_eq!(blocked_drain["result"]["acquired"], json!(false));

        drop(held);

        let drain = worker
            .control(&json!({"id": 3, "method": "lmemory/drain"}))
            .unwrap();
        assert_eq!(drain["result"]["transcripts_busy"], json!(false));
        assert_eq!(drain["result"]["busy"], json!(false));
        assert_eq!(drain["result"]["acquired"], json!(true));
        assert_eq!(drain["result"]["draining"], json!(true));
        for lane in worker.lanes.iter() {
            assert_eq!(*lane.lock().unwrap(), Some(worker.until));
        }
    }
}
