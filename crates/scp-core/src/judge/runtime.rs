use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::provider::{HttpJudgeClient, JudgeClient, ProviderError};
use super::verdict::{PROMPT_VERSION, Verdict, parse_verdict, prefilter, prompt, sort_categories};

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// A judge budget a send would pass: its message, and the seconds until it has room again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exhausted {
    pub message: String,
    pub retry_after: i64,
}

pub fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

pub struct VerdictCache {
    entries: VecDeque<(String, Verdict, i64)>,
    max: usize,
}

impl Default for VerdictCache {
    fn default() -> Self {
        Self::new(1000)
    }
}

impl VerdictCache {
    pub fn new(max: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            max,
        }
    }
    pub fn get(&mut self, key: &str, now: i64) -> Option<Verdict> {
        let i = self.entries.iter().position(|entry| entry.0 == key)?;
        let entry = self.entries.remove(i)?;
        if entry.2 <= now {
            return None;
        }
        let result = entry.1.clone();
        self.entries.push_back(entry);
        Some(result)
    }
    pub fn set(&mut self, key: String, verdict: &Verdict, now: i64) {
        let ttl = match verdict.verdict.as_str() {
            "pass" | "redact" => 86_400_000,
            "refuse" => 3_600_000,
            _ => return,
        };
        if verdict.source == "error" {
            return;
        }
        self.entries.retain(|entry| entry.0 != key);
        self.entries.push_back((key, verdict.clone(), now + ttl));
        while self.entries.len() > self.max {
            self.entries.pop_front();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    Call,
    Probe,
    Open,
}

#[derive(Default)]
struct BreakerState {
    failures: VecDeque<(String, i64)>,
    until: Option<i64>,
    probing: bool,
}

#[derive(Default)]
pub struct JudgeBreaker {
    scopes: VecDeque<(String, BreakerState)>,
}

impl JudgeBreaker {
    pub fn admit(&mut self, scope: &str, now: i64) -> Admission {
        let Some((_, state)) = self.scopes.iter_mut().find(|(s, _)| s == scope) else {
            return Admission::Call;
        };
        let Some(until) = state.until else {
            return Admission::Call;
        };
        if now < until || state.probing {
            return Admission::Open;
        }
        state.probing = true;
        Admission::Probe
    }
    pub fn success(&mut self, scope: &str, admission: Admission) {
        if admission == Admission::Probe {
            self.scopes.retain(|(s, _)| s != scope);
        }
    }
    pub fn release(&mut self, scope: &str, admission: Admission) {
        if admission == Admission::Probe
            && let Some((_, state)) = self.scopes.iter_mut().find(|(s, _)| s == scope)
        {
            state.probing = false;
        }
    }
    pub fn failure(&mut self, scope: &str, admission: Admission, body_hash: String, now: i64) {
        if !self.scopes.iter().any(|(s, _)| s == scope) {
            self.scopes
                .push_back((scope.into(), BreakerState::default()));
            if self.scopes.len() > 256 {
                self.scopes.pop_front();
            }
        }
        let state = &mut self
            .scopes
            .iter_mut()
            .find(|(s, _)| s == scope)
            .expect("tracked scope")
            .1;
        if admission == Admission::Probe {
            state.probing = false;
            state.until = Some(now + 30_000);
            return;
        }
        if state.until.is_some() {
            return;
        }
        state
            .failures
            .retain(|(hash, at)| *at > now - 60_000 && *hash != body_hash);
        state.failures.push_back((body_hash, now));
        if state.failures.len() >= 3 {
            state.failures.clear();
            state.until = Some(now + 30_000);
        }
    }
}

/// One model call a judgement needs: what to ask, and what [`JudgeGate::settle`] needs to read the answer.
pub struct Call {
    key: String,
    prompt: String,
    timeout: Duration,
    client: Arc<dyn JudgeClient>,
    admission: Admission,
    scope: String,
    fail: String,
    model: Option<String>,
    body: String,
    started: i64,
}

impl Call {
    /// the model's answer within the policy's timeout; it needs no broker state, so it runs off the core
    pub async fn ask(&self) -> Result<String, ProviderError> {
        tokio::time::timeout(self.timeout, self.client.judge(&self.prompt))
            .await
            .unwrap_or(Err(ProviderError::Outage))
    }
}

/// A shadow verdict a delivered send still owes the audit once its model calls are answered.
pub struct Shadow {
    pub endpoint: String,
    pub message: Option<String>,
    pub body: String,
    pub from: String,
    pub groups: Vec<(String, Vec<String>)>,
    /// the topic of a publish
    pub topic: Option<String>,
}

#[derive(Default)]
pub struct JudgeGate {
    pub policy: Option<Value>,
    version: String,
    client: Option<Arc<dyn JudgeClient>>,
    injected: Option<Arc<dyn JudgeClient>>,
    rates: [Option<usize>; 4],
    cache: VerdictCache,
    breaker: JudgeBreaker,
    spent: HashMap<String, Vec<i64>>,
    /// set while a request may leave its model calls for after the core is released
    deferring: bool,
    pending: Vec<Call>,
    /// verdicts answered off the core for the request judged again now, by call key
    answers: HashMap<String, Verdict>,
    /// the budget entries this request's last judgement charged, refunded when it is judged again
    charged: Vec<(String, i64)>,
    pub shadow: Option<Shadow>,
}

impl JudgeGate {
    /// `rates`: judged sends per endpoint per minute and hour, then per lineage tree per minute and hour; None is uncapped
    pub fn new(rates: [Option<u64>; 4]) -> Self {
        Self {
            rates: rates.map(|n| n.map(|n| n as usize)),
            ..Default::default()
        }
    }
    pub fn configure(&mut self, policy: Option<&Value>) {
        self.policy = policy.cloned();
        self.version = policy.map(|p| hash(&p.to_string())).unwrap_or_default();
        self.client = self.injected.clone();
        if let Some(model) = policy
            .filter(|p| p["mode"] != "off")
            .and_then(|p| p.get("model"))
            && self.injected.is_none()
            && HttpJudgeClient::key(model).is_some()
        {
            self.client = Some(Arc::new(HttpJudgeClient::new(model.clone())));
        }
    }

    pub fn set_client(&mut self, client: Arc<dyn JudgeClient>) {
        self.injected = Some(client.clone());
        self.client = Some(client);
    }

    pub fn sweep(&mut self, now: i64) {
        self.spent
            .retain(|_, times| times.last().is_some_and(|at| *at > now - 3_600_000));
    }

    /// starts a round of a request: with `defer`, model calls wait for [`Self::take_pending`]; `refund` is what an earlier round of
    /// the same request charged, given back so this round is charged against the budgets as they stand now
    pub fn begin_round(&mut self, defer: bool, refund: Vec<(String, i64)>) {
        self.deferring = defer;
        self.refund(refund);
        self.charged.clear();
        self.pending.clear();
        self.shadow = None;
    }

    pub fn refund(&mut self, charges: Vec<(String, i64)>) {
        for (key, at) in charges {
            if let Some(spent) = self.spent.get_mut(&key)
                && let Some(i) = spent.iter().rposition(|t| *t == at)
            {
                spent.remove(i);
            }
        }
    }

    /// what this round charged the budgets
    pub fn take_charged(&mut self) -> Vec<(String, i64)> {
        std::mem::take(&mut self.charged)
    }

    /// ends a round: answers it did not use are dropped, so no later request reads them
    pub fn end_round(&mut self) {
        self.deferring = false;
        self.answers.clear();
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn take_pending(&mut self) -> Vec<Call> {
        std::mem::take(&mut self.pending)
    }

    /// lets go of calls that will not be made, so a breaker probe among them does not stay taken
    pub fn abandon(&mut self, calls: Vec<Call>) {
        for call in calls {
            if call.fail == "prefilter" {
                self.breaker.release(&call.scope, call.admission);
            }
        }
    }

    /// reads the answers of calls made off the core into verdicts the next round uses in place of calling again
    pub fn deposit(&mut self, calls: Vec<Call>, answers: Vec<Result<String, ProviderError>>) {
        for (call, answer) in calls.into_iter().zip(answers) {
            let key = call.key.clone();
            let verdict = self.settle(call, answer);
            self.answers.insert(key, verdict);
        }
    }

    pub fn spend(&mut self, from: &str, tree: &str, now: i64) -> Result<(), Exhausted> {
        let policy = self.policy.as_ref().expect("judge policy");
        let minute = match &policy["budget"]["per_minute"] {
            Value::Null => Some(120),
            v => v.as_u64().map(|n| n as usize),
        };
        let hour = match &policy["budget"]["per_hour"] {
            Value::Null => Some(1200),
            v => v.as_u64().map(|n| n as usize),
        };
        let budgets = [
            (
                format!("ep:{from}"),
                self.rates[0],
                self.rates[1],
                "from this endpoint",
            ),
            (
                format!("tree:{tree}"),
                self.rates[2],
                self.rates[3],
                "from this lineage tree",
            ),
            ("*".to_owned(), minute, hour, "on this broker"),
        ];
        for (key, minute, hour, what) in &budgets {
            let spent = self.spent.entry(key.clone()).or_default();
            spent.retain(|at| *at > now - 3_600_000);
            for (limit, window) in [(*minute, 60_000), (*hour, 3_600_000)] {
                let Some(limit) = limit else {
                    continue;
                };
                let times: Vec<_> = spent.iter().filter(|at| **at > now - window).collect();
                if times.len() >= limit {
                    return Err(Exhausted {
                        message: format!("{limit} judged messages {what} in {} s", window / 1000),
                        retry_after: ((times[0] + window - now + 999) / 1000).max(1),
                    });
                }
            }
        }
        for (key, _, _, _) in budgets {
            self.spent.entry(key.clone()).or_default().push(now);
            self.charged.push((key, now));
        }
        Ok(())
    }

    pub async fn judge(
        &mut self,
        body: &str,
        from: &str,
        groups: &[(String, Vec<String>)],
    ) -> Verdict {
        let mut verdicts = Vec::new();
        for (boundary, to) in groups {
            verdicts.push(self.run(body, from, to, boundary).await);
        }
        let rank = |v: &Verdict| match v.verdict.as_str() {
            "refuse" => 3,
            "hold" => 2,
            "redact" => 1,
            _ => 0,
        };
        let mut verdict = verdicts
            .iter()
            .reduce(|a, b| if rank(b) > rank(a) { b } else { a })
            .expect("judge boundaries")
            .clone();
        verdict.categories = verdicts.iter().flat_map(|v| v.categories.clone()).collect();
        sort_categories(&mut verdict.categories);
        verdict.redactions.clear();
        for v in verdicts {
            for redaction in v.redactions {
                if !verdict
                    .redactions
                    .iter()
                    .any(|r| r.quote == redaction.quote)
                {
                    verdict.redactions.push(redaction);
                }
            }
        }
        verdict
    }

    async fn run(&mut self, body: &str, from: &str, to: &[String], boundary: &str) -> Verdict {
        let started = now_ms();
        let pre = prefilter(body);
        if pre.secret.is_some() {
            return pre.verdict("");
        }
        let key = hash(
            &json!([
                "local",
                self.version,
                PROMPT_VERSION,
                boundary,
                body,
                from,
                to
            ])
            .to_string(),
        );
        if let Some(answered) = self.answers.remove(&key) {
            return answered;
        }
        if let Some(mut cached) = self.cache.get(&key, started) {
            cached.source = "cache".into();
            cached.ms = Some(now_ms() - started);
            return cached;
        }
        let Some(client) = self.client.clone() else {
            return pre.verdict(
                if self
                    .policy
                    .as_ref()
                    .is_some_and(|p| p.get("model").is_some())
                {
                    " (judge_unavailable)"
                } else {
                    ""
                },
            );
        };
        let policy = self.policy.as_ref().expect("judge policy");
        let fail = policy["fail"].as_str().unwrap_or("open").to_owned();
        let model = policy["model"]["id"].as_str().map(str::to_owned);
        let scope = hash(&policy["model"].to_string());
        let admission = if fail == "prefilter" {
            self.breaker.admit(&scope, started)
        } else {
            Admission::Call
        };
        if admission == Admission::Open {
            return pre.verdict(" (judge_unavailable)");
        }
        let call = Call {
            key,
            prompt: prompt(body, boundary, from, to, &pre),
            timeout: Duration::from_secs(policy["timeout_s"].as_u64().unwrap_or(12)),
            client,
            admission,
            scope,
            fail,
            model,
            body: body.to_owned(),
            started,
        };
        if self.deferring {
            self.pending.push(call);
            return pre.verdict(" (judge_pending)");
        }
        let result = call.ask().await;
        self.settle(call, result)
    }

    /// the verdict of a model call's answer, minding the breaker and the cache as the call's own run would
    fn settle(&mut self, call: Call, result: Result<String, ProviderError>) -> Verdict {
        let Call {
            key,
            admission,
            scope,
            fail,
            model,
            body,
            started,
            ..
        } = call;
        let body = body.as_str();
        let pre = prefilter(body);
        if fail == "prefilter" {
            match &result {
                Ok(_) => self.breaker.success(&scope, admission),
                Err(ProviderError::Outage) => {
                    self.breaker
                        .failure(&scope, admission, hash(body), now_ms())
                }
                _ => self.breaker.release(&scope, admission),
            }
        }
        if matches!(result, Err(ProviderError::NoKey)) && fail == "prefilter" {
            return pre.verdict(" (judge_unavailable)");
        }
        let mut verdict = match result
            .ok()
            .and_then(|answer| parse_verdict(&answer, body).ok())
        {
            Some(mut v) => {
                for r in pre.redactions {
                    if !v
                        .redactions
                        .iter()
                        .any(|existing| existing.quote == r.quote)
                    {
                        v.redactions.push(r);
                    }
                }
                if v.verdict == "pass" && !v.redactions.is_empty() {
                    v.verdict = "redact".into();
                }
                if pre.categories.iter().any(|c| c == "pii") {
                    v.categories.push("pii".into());
                    sort_categories(&mut v.categories);
                }
                v
            }
            None => Verdict {
                verdict: if fail == "open" {
                    if pre.redactions.is_empty() {
                        "pass"
                    } else {
                        "redact"
                    }
                } else {
                    "hold"
                }
                .into(),
                categories: pre.categories,
                reason: "judge_unavailable".into(),
                redactions: pre.redactions,
                source: "error".into(),
                prompt_version: PROMPT_VERSION.into(),
                model: None,
                ms: None,
            },
        };
        verdict.model = model;
        self.cache.set(key, &verdict, now_ms());
        verdict.ms = Some(now_ms() - started);
        verdict
    }
}
