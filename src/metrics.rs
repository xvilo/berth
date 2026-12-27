//! `/metrics`: counts for Prometheus, or an OpenTelemetry collector's
//! Prometheus receiver, to read. It has its own address and no token, as
//! those expect, so it tells nothing about who or what: no repositories,
//! branches, session ids or links.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{Display, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::http::header;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::time::{Instant, MissedTickBehavior};

use crate::sessions::{Error, Seen, Sessions, State};

const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";
/// How often the sessions are looked at, whether or not anyone reads the page.
const INTERVAL: Duration = Duration::from_secs(30);
/// Less than [`INTERVAL`], and more than one pod may take to answer.
const OBSERVE_TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) const TOOLS: [&str; 4] = [
    "list_sessions",
    "session_status",
    "start_session",
    "stop_session",
];
const STATES: [&str; 6] = [
    "starting",
    "waiting_for_login",
    "connected",
    "failed",
    "stopping",
    "unknown",
];
const STARTS: [&str; 11] = [
    "started",
    "existing",
    "invalid",
    "not_allowed",
    "limit_reached",
    "still_stopping",
    "access_not_limited",
    "docker_not_allowed",
    "without_docker",
    "github",
    "error",
];
const STOPS: [&str; 6] = [
    "stopped",
    "discarded",
    "not_found",
    "unsaved_work",
    "unchecked",
    "error",
];
const ERROR_SOURCES: [&str; 2] = ["tools", "statistics"];

const CALL_BUCKETS: [f64; 9] = [0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 10.0, 30.0];
const CONNECT_BUCKETS: [f64; 8] = [15.0, 30.0, 60.0, 120.0, 180.0, 300.0, 600.0, 1800.0];

fn state_label(state: Option<State>) -> &'static str {
    match state {
        Some(State::Starting) => "starting",
        Some(State::WaitingForLogin) => "waiting_for_login",
        Some(State::Connected) => "connected",
        Some(State::Failed) => "failed",
        Some(State::Stopping) => "stopping",
        None => "unknown",
    }
}

fn outcome(err: &Error) -> &'static str {
    match err {
        Error::InvalidName(_) => "invalid",
        Error::NotAllowed(_) | Error::UnknownHost { .. } | Error::NoToken(_) => "not_allowed",
        Error::LimitReached(_) => "limit_reached",
        Error::StillStopping(_) => "still_stopping",
        Error::NotFound(_) => "not_found",
        Error::UnsavedWork { .. } => "unsaved_work",
        Error::Unchecked { .. } => "unchecked",
        Error::AccessNotLimited(_) => "access_not_limited",
        Error::DockerNotAllowed(_) => "docker_not_allowed",
        Error::WithoutDocker(_) => "without_docker",
        Error::GitHub(_) => "github",
        Error::Kube(_) => "error",
    }
}

type Tally = BTreeMap<&'static str, u64>;

struct Histogram<const N: usize> {
    bounds: [f64; N],
    /// Not cumulative, unlike on the page.
    counts: [u64; N],
    count: u64,
    sum: f64,
}

impl<const N: usize> Histogram<N> {
    fn new(bounds: [f64; N]) -> Self {
        Self {
            bounds,
            counts: [0; N],
            count: 0,
            sum: 0.0,
        }
    }

    fn add(&mut self, seconds: f64) {
        if let Some(bucket) = self.bounds.iter().position(|bound| seconds <= *bound) {
            self.counts[bucket] += 1;
        }
        self.count += 1;
        self.sum += seconds;
    }
}

struct Observation {
    at: Instant,
    states: Tally,
    oldest: Option<i64>,
}

/// Counts since berth started.
struct Counts {
    starts: Tally,
    stops: Tally,
    /// By tool and whether it worked.
    calls: BTreeMap<(&'static str, bool), u64>,
    call_times: BTreeMap<&'static str, Histogram<9>>,
    kubernetes_errors: Tally,
    /// Sessions this berth started that haven't been seen connected yet.
    connecting: BTreeSet<String>,
    connect_times: Histogram<8>,
    observation: Option<Observation>,
}

pub struct Metrics {
    started: SystemTime,
    counts: Mutex<Counts>,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            started: SystemTime::now(),
            counts: Mutex::new(Counts {
                starts: Tally::new(),
                stops: Tally::new(),
                calls: BTreeMap::new(),
                call_times: TOOLS
                    .map(|tool| (tool, Histogram::new(CALL_BUCKETS)))
                    .into(),
                kubernetes_errors: Tally::new(),
                connecting: BTreeSet::new(),
                connect_times: Histogram::new(CONNECT_BUCKETS),
                observation: None,
            }),
        }
    }
}

impl Metrics {
    fn change(&self, change: impl FnOnce(&mut Counts)) {
        change(&mut self.counts.lock().unwrap_or_else(PoisonError::into_inner));
    }

    pub(crate) fn started(&self, id: &str) {
        self.change(|counts| {
            *counts.starts.entry("started").or_default() += 1;
            counts.connecting.insert(id.to_owned());
        });
    }

    pub(crate) fn found_existing(&self) {
        self.change(|counts| *counts.starts.entry("existing").or_default() += 1);
    }

    pub(crate) fn not_started(&self, err: &Error) {
        self.change(|counts| *counts.starts.entry(outcome(err)).or_default() += 1);
    }

    pub(crate) fn stopped(&self, id: &str, discard_work: bool) {
        let outcome = if discard_work { "discarded" } else { "stopped" };
        self.change(|counts| {
            *counts.stops.entry(outcome).or_default() += 1;
            counts.connecting.remove(id);
        });
    }

    pub(crate) fn not_stopped(&self, err: &Error) {
        self.change(|counts| *counts.stops.entry(outcome(err)).or_default() += 1);
    }

    pub(crate) fn tool_failed_on_kubernetes(&self) {
        self.change(|counts| *counts.kubernetes_errors.entry("tools").or_default() += 1);
    }

    pub(crate) fn called(&self, tool: &str, worked: bool, duration: Duration) {
        let Some(tool) = TOOLS.into_iter().find(|known| *known == tool) else {
            return;
        };
        self.change(|counts| {
            *counts.calls.entry((tool, worked)).or_default() += 1;
            if let Some(times) = counts.call_times.get_mut(tool) {
                times.add(duration.as_secs_f64());
            }
        });
    }

    fn observed(&self, sessions: &[Seen]) {
        self.change(|counts| {
            let mut states = Tally::new();
            for session in sessions {
                *states.entry(state_label(session.state)).or_default() += 1;
                match (session.state, session.created, session.connected) {
                    (Some(State::Connected), Some(created), Some(connected))
                        if counts.connecting.remove(&session.id) =>
                    {
                        let seconds = u32::try_from(connected - created).unwrap_or_default();
                        counts.connect_times.add(seconds.into());
                    }
                    // From here on it's a person who takes the time.
                    (Some(State::WaitingForLogin), ..) => {
                        counts.connecting.remove(&session.id);
                    }
                    _ => {}
                }
            }
            counts.observation = Some(Observation {
                at: Instant::now(),
                states,
                oldest: sessions.iter().filter_map(|session| session.created).min(),
            });
        });
    }

    fn not_observed(&self) {
        self.change(|counts| {
            *counts.kubernetes_errors.entry("statistics").or_default() += 1;
            counts.observation = None;
        });
    }

    /// Series that can be known beforehand are there from the start, at 0:
    /// one that shows up at 1 looks as if nothing had been counted.
    fn write(&self, page: &mut Page) {
        let counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);

        page.gauge(
            "process_start_time_seconds",
            "When berth started, in seconds since 1970.",
        );
        let started = self.started.duration_since(UNIX_EPOCH).unwrap_or_default();
        page.value(&[], started.as_secs());

        let observation = counts
            .observation
            .as_ref()
            .filter(|observation| observation.at.elapsed() < INTERVAL * 3);
        page.gauge(
            "berth_sessions_readable",
            "1 when berth could list the sessions. While it can't, the other session gauges are absent.",
        );
        page.value(&[], u8::from(observation.is_some()));
        if let Some(observation) = observation {
            page.gauge(
                "berth_sessions",
                "Sessions by state, unknown when the pod didn't answer.",
            );
            page.tally("state", &STATES, &observation.states);
            if let Some(oldest) = observation.oldest {
                page.gauge(
                    "berth_oldest_session_created_timestamp_seconds",
                    "When the oldest session was started, in seconds since 1970.",
                );
                page.value(&[], oldest);
            }
        }

        page.counter(
            "berth_session_starts_total",
            "Requests to start a session, by what came of them.",
        );
        page.tally("outcome", &STARTS, &counts.starts);
        page.counter(
            "berth_session_stops_total",
            "Requests to stop a session, by what came of them. Discarded ones were removed without looking for unsaved work.",
        );
        page.tally("outcome", &STOPS, &counts.stops);
        page.histogram(
            "berth_session_connect_seconds",
            "Time from starting a session until it first connected, without sessions that waited for a login or that berth restarted during.",
        );
        page.buckets(&[], &counts.connect_times);

        page.counter("berth_mcp_calls_total", "Tools used over MCP.");
        for tool in TOOLS {
            for (worked, result) in [(true, "ok"), (false, "error")] {
                let count = counts.calls.get(&(tool, worked)).copied();
                page.value(
                    &[("tool", tool), ("result", result)],
                    count.unwrap_or_default(),
                );
            }
        }
        page.histogram(
            "berth_mcp_call_duration_seconds",
            "How long tools took to answer.",
        );
        for (tool, times) in &counts.call_times {
            page.buckets(&[("tool", tool)], times);
        }

        page.counter(
            "berth_kubernetes_errors_total",
            "Times the Kubernetes API failed a tool or these statistics.",
        );
        page.tally("source", &ERROR_SOURCES, &counts.kubernetes_errors);
    }
}

/// The Prometheus text format, version 0.0.4. Label values are all berth's
/// own words, so nothing needs escaping.
#[derive(Default)]
struct Page {
    text: String,
    name: &'static str,
}

impl Page {
    fn gauge(&mut self, name: &'static str, help: &str) {
        self.family(name, "gauge", help);
    }

    fn counter(&mut self, name: &'static str, help: &str) {
        self.family(name, "counter", help);
    }

    fn histogram(&mut self, name: &'static str, help: &str) {
        self.family(name, "histogram", help);
    }

    fn family(&mut self, name: &'static str, kind: &str, help: &str) {
        self.name = name;
        let _ = writeln!(self.text, "# HELP {name} {help}\n# TYPE {name} {kind}");
    }

    /// One series of the family begun last.
    fn value(&mut self, labels: &[(&str, &str)], value: impl Display) {
        self.series("", labels, value);
    }

    fn series(&mut self, suffix: &str, labels: &[(&str, &str)], value: impl Display) {
        let labels: Vec<_> = labels
            .iter()
            .map(|(label, text)| format!("{label}=\"{text}\""))
            .collect();
        let labels = if labels.is_empty() {
            String::new()
        } else {
            format!("{{{}}}", labels.join(","))
        };
        let _ = writeln!(self.text, "{}{suffix}{labels} {value}", self.name);
    }

    fn tally(&mut self, label: &str, texts: &[&str], tally: &Tally) {
        for text in texts {
            let count = tally.get(text).copied().unwrap_or_default();
            self.value(&[(label, text)], count);
        }
    }

    fn buckets<const N: usize>(&mut self, labels: &[(&str, &str)], histogram: &Histogram<N>) {
        let mut below = 0;
        for (bound, count) in histogram.bounds.iter().zip(histogram.counts) {
            below += count;
            let bound = bound.to_string();
            self.series("_bucket", &[labels, &[("le", &bound)]].concat(), below);
        }
        let all = [labels, &[("le", "+Inf")]].concat();
        self.series("_bucket", &all, histogram.count);
        self.series("_sum", labels, histogram.sum);
        self.series("_count", labels, histogram.count);
    }
}

pub(crate) fn render(sessions: &Sessions) -> String {
    let mut page = Page::default();
    page.gauge("berth_build_info", "The running version.");
    page.value(&[("version", env!("CARGO_PKG_VERSION"))], 1);
    page.gauge("berth_session_limit", "The most sessions berth allows.");
    page.value(&[], sessions.limit());
    sessions.metrics().write(&mut page);
    page.text
}

async fn observe(sessions: &Sessions) {
    let failure = match tokio::time::timeout(OBSERVE_TIMEOUT, sessions.observe()).await {
        Ok(Ok(seen)) => return sessions.metrics().observed(&seen),
        Ok(Err(err)) => err.to_string(),
        Err(_) => "no answer in time".to_owned(),
    };
    tracing::warn!("no statistics about sessions: {failure}");
    sessions.metrics().not_observed();
}

fn routes(sessions: Arc<Sessions>) -> Router {
    let page = get(move || {
        let text = render(&sessions);
        async move { ([(header::CONTENT_TYPE, CONTENT_TYPE)], text) }
    });
    Router::new().route("/metrics", page)
}

/// Serves `/metrics` and keeps its numbers about sessions up to date.
pub async fn serve(listener: TcpListener, sessions: Arc<Sessions>) {
    let observing = async {
        let mut ticks = tokio::time::interval(INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            observe(&sessions).await;
        }
    };
    let serving = axum::serve(listener, routes(sessions.clone())).into_future();
    tokio::select! {
        () = observing => {}
        stopped = serving => tracing::error!("the metrics server stopped: {stopped:?}"),
    }
}

#[cfg(test)]
mod tests;
