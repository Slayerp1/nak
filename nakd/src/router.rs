//! Programmatic `nakd::Router` of an app, its segment matcher, and the jobs that run its handlers on the router threads.
//! A handler runs once or not at all, and a panic inside it answers its request and leaves its router thread alive.
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::error::Error;
use std::fmt;
use std::fmt::Write as _;
use std::net::IpAddr;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use std::time::Instant;

use bytes::Bytes;

use nak_abi::nak_file::NAK_FILE_SUFFIX;
use nak_abi::route::{decode_percent, split_query_params};
use nak_abi::wire::{
    CONTENT_BYTES, CONTENT_UTF8, MAX_SQE_RECV_BYTES, MetaPairs, OUTCOME_APP_ERROR, OUTCOME_OK, OUTCOME_RETRY_1RTT,
    TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_PROTOCOL_ERROR, TRANSPORT_ERR_UPSTREAM_UNAVAILABLE,
};
use nak_pack::site::ROOT_STEM;

use crate::catalog::Catalog;
use crate::core::{BodyOutcome, CallOp, Completion, CompletionSender, ExchangeId, RequestHead};
use crate::limits::{FailureKind, MemoryGuard, RouterJobSlot};
use crate::static_files::STATIC_CHUNK_BYTES;
use crate::stream::{StreamWriter, open_stream};
use crate::upstream::{find_skip_reason, format_app_suffix};

const MIN_ROUTER_WORKERS: usize = 2;
const MAX_ROUTER_WORKERS: usize = 16;
const MAX_PANIC_MESSAGE_BYTES: usize = 1024;
const JOB_QUEUED: u8 = 0;
const JOB_RUNNING: u8 = 1;
const JOB_CANCELLED: u8 = 2;

/// The routes of an app served by `nakd`, passed to `nakd::run` or `Server::start`. `Router::new()` holds the routes
/// of the root app, and `.app(slug, router)` mounts the routes of the app `slug`. A `Router` without routes serves
/// the folder as `nakd` does.
///
/// A route pattern holds static segments, named segments starting with a colon, and an optional trailing rest segment
/// starting with `*`. Matching ranks static segments over named ones over a rest segment, `/` holds zero segments,
/// and ties go to the route added first. Invalid patterns, `.router_workers(0)`, `.app("", ..)`, duplicate mounts,
/// missing apps, and conflicts with `--upstream` are reported when `Server::start` runs.
///
/// A `QUERY` or `STREAM` without a matching route reads a static file, while an `ACTION` without one answers
/// `NotFound`. Apps declaring `prefetch_route = true` also run a matching `.query` route on load (with no metadata and
/// no body, and `req.is_0rtt()` reflecting whether the load ran in 0-RTT). `Reply` and `AppError` bodies are capped at
/// 16 MiB (`TRANSPORT_ERR_OVERSIZED` above that).
#[derive(Default)]
pub struct Router {
    routes: Vec<Route>,
    apps: Vec<(String, Router)>,
    router_workers: Option<usize>,
    errors: Vec<String>,
}

impl Router {
    /// Creates an empty `Router` with zero registered routes or mounted sub-apps.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a `QUERY` route. A query is eligible for 0-RTT, so a handler that needs 1-RTT returns
    /// `Reply::retry_1rtt()` when `req.is_0rtt()`. Also handles route prefetches for apps declaring
    /// `prefetch_route = true` (with no metadata and no body).
    pub fn query(
        self,
        pattern: &str,
        handler: impl Fn(&Request) -> Result<Reply, AppError> + Send + Sync + 'static,
    ) -> Self {
        self.add_route(CallOp::Query, pattern, RouteHandler::Unary(Arc::new(handler)))
    }

    /// Adds an `ACTION` route. Its handler starts once the last byte of the request body has arrived.
    pub fn action(
        self,
        pattern: &str,
        handler: impl Fn(&Request) -> Result<Reply, AppError> + Send + Sync + 'static,
    ) -> Self {
        self.add_route(CallOp::Action, pattern, RouteHandler::Unary(Arc::new(handler)))
    }

    /// Adds a `STREAM` route that answers with `content_type`. Its handler gets the `StreamWriter` of the stream, and
    /// the stream opens with what was pushed once the handler returns `Ok`. An `Err` answers the error and drops them.
    pub fn stream(
        self,
        pattern: &str,
        content_type: u16,
        handler: impl Fn(&Request, StreamWriter) -> Result<(), AppError> + Send + Sync + 'static,
    ) -> Self {
        let handler = RouteHandler::Stream {
            content_type,
            handler: Arc::new(handler),
        };
        self.add_route(CallOp::Stream, pattern, handler)
    }

    /// Mounts the routes of the app `slug`, whose `.nak` sits in the served folder. Apps mount on the top `Router`
    /// only, and mounting an app that also has an `--upstream` of the same slug fails at start.
    pub fn app(mut self, slug: &str, router: Router) -> Self {
        self.apps.push((slug.to_owned(), router));
        self
    }

    /// Sets the number of router threads that run the handlers, `available_parallelism` clamped to `2..=16` by
    /// default. It belongs on the top `Router`.
    pub fn router_workers(mut self, count: usize) -> Self {
        self.router_workers = Some(count);
        self
    }

    pub(crate) fn has_routes(&self) -> bool {
        !self.routes.is_empty() || self.apps.iter().any(|(_, app)| app.has_routes())
    }

    pub(crate) fn has_mount(&self, slug: &str) -> bool {
        if slug.is_empty() {
            !self.routes.is_empty()
        } else {
            self.apps.iter().any(|(name, _)| name == slug)
        }
    }

    pub(crate) fn calculate_workers(&self, parallelism: usize) -> usize {
        if !self.has_routes() {
            return 0;
        }
        self.router_workers
            .unwrap_or(parallelism.clamp(MIN_ROUTER_WORKERS, MAX_ROUTER_WORKERS))
    }

    pub(crate) fn validate(
        &self,
        catalog: &Catalog,
        single_file: Option<&Path>,
        notices: &[String],
    ) -> Result<(), String> {
        self.validate_top_router()?;
        if !self.routes.is_empty() && catalog.find_app(b"").is_none() {
            let file = format!("{ROOT_STEM}{NAK_FILE_SUFFIX}");
            return Err(match find_skip_reason(notices, &file) {
                Some(reason) => format!("the routes of the root app need {file}, which was skipped, {reason}"),
                None => format!("the routes of the root app need {file} in the served folder"),
            });
        }
        for (index, (slug, app)) in self.apps.iter().enumerate() {
            if slug.is_empty() {
                return Err(".app(\"\", ..) names the root app, whose routes go on the top Router".to_owned());
            }
            if self.apps.iter().take(index).any(|(other, _)| other == slug) {
                return Err(format!("the app '{slug}' is mounted twice"));
            }
            if let Some(error) = app.errors.first() {
                return Err(error.clone());
            }
            if app.router_workers.is_some() {
                return Err(format!(
                    ".router_workers(n) is set on the Router of the app '{slug}', and it belongs on the top Router"
                ));
            }
            if !app.apps.is_empty() {
                return Err(format!(
                    "the Router of the app '{slug}' mounts further apps, and apps mount on the top Router"
                ));
            }
            if catalog.find_app(slug.as_bytes()).is_none() {
                let file = format!("{slug}{NAK_FILE_SUFFIX}");
                if let Some(reason) = find_skip_reason(notices, &file) {
                    return Err(format!(
                        "the routes of the app '{slug}' need {file}, which was skipped, {reason}"
                    ));
                }
                let mut error = format!("the routes of the app '{slug}' need {file} in the served folder");
                if let Some(file) = single_file {
                    let _ = write!(error, ", and {} is served as the root app", file.display());
                }
                return Err(error);
            }
        }
        Ok(())
    }

    /// Checks a `Router` served as a backend. A request of the gateway carries the route of one app without its slug,
    /// and a route that does not match has no folder to read, so the routes sit on the top `Router`.
    pub(crate) fn validate_backend(&self) -> Result<(), String> {
        self.validate_top_router()?;
        if let Some((slug, _)) = self.apps.first() {
            return Err(format!(
                "a Router served as a backend holds the routes of one app on the top Router, and .app(\"{slug}\", ..) mounts another app"
            ));
        }
        if self.routes.is_empty() {
            return Err("a Router served as a backend needs at least one route".to_owned());
        }
        Ok(())
    }

    /// Finds the route of `op` on `route` of the app `slug`, ranking static segments over named ones over the rest
    /// segment, and takes the first route on a tie.
    pub(crate) fn find_route(&self, op: CallOp, slug: &str, route: &str) -> Option<RouteMatch> {
        let app = if slug.is_empty() {
            self
        } else {
            &self.apps.iter().find(|(name, _)| name == slug)?.1
        };
        if app.routes.is_empty() {
            return None;
        }
        let (path, _) = split_route(route);
        let parts = split_path(path);
        app.routes
            .iter()
            .filter(|candidate| candidate.route_bound.op == op)
            .filter_map(|candidate| candidate.match_path(path.len(), &parts))
            .min_by(|(rank, _), (other, _)| rank.cmp(other))
            .map(|(_, found)| found)
    }

    fn add_route(mut self, op: CallOp, pattern: &str, handler: RouteHandler) -> Self {
        match parse_pattern(pattern) {
            Ok(segments) => self.routes.push(Route {
                segments,
                handler,
                route_bound: Arc::new(RouteBound {
                    op,
                    pattern: pattern.into(),
                    bytes: AtomicUsize::new(STATIC_CHUNK_BYTES),
                }),
            }),
            Err(error) => self.errors.push(error),
        }
        self
    }

    /// Checks the routes added to the top `Router` and its count of router threads.
    fn validate_top_router(&self) -> Result<(), String> {
        if let Some(error) = self.errors.first() {
            return Err(error.clone());
        }
        if self.router_workers == Some(0) {
            return Err(".router_workers(n) needs at least 1 router thread".to_owned());
        }
        Ok(())
    }
}

/// Decoded request passed to a `Router` handler.
pub struct Request {
    head: RequestHead,
    params: Vec<ParamSpan>,
    body: Bytes,
}

impl Request {
    /// Target app slug, empty (`""`) for the root app.
    pub fn slug(&self) -> &str {
        &self.head.slug
    }

    /// The path of the route without its `?query`.
    pub fn path(&self) -> &str {
        split_route(&self.head.route).0
    }

    /// The query after the `?` of the route, empty when the route has none.
    pub fn query(&self) -> &str {
        split_route(&self.head.route).1
    }

    /// Raw `/path?query` as sent by the client without percent-decoding.
    pub fn raw_route(&self) -> &str {
        &self.head.route
    }

    /// The named or rest segment `name` of the route pattern, percent-decoded and borrowed without a `%`. The value is
    /// input of the client and may hold `/`, `\`, `..` or a NUL byte, and `raw_route()` gives the route as it came.
    pub fn param(&self, name: &str) -> Option<Cow<'_, str>> {
        let span = self.params.iter().find(|span| &*span.name == name)?;
        Some(decode_component(&self.head.route[span.start..span.end]))
    }

    /// The first query parameter `name`, percent-decoded and borrowed without a `%`.
    pub fn query_param(&self, name: &str) -> Option<Cow<'_, str>> {
        split_query_params(self.query())
            .find(|(key, _)| decode_component(key) == name)
            .map(|(_, value)| decode_component(value))
    }

    /// Wire content type (`CONTENT_*` in `0..=255` or an app-defined tag in `256..=65535`) declared by the client.
    pub fn content_type(&self) -> u16 {
        self.head.content_type
    }

    /// The whole body, which a handler keeps by cloning it in O(1).
    pub fn body(&self) -> &Bytes {
        &self.body
    }

    /// The validated metadata pairs as they came on the wire.
    pub fn meta(&self) -> &[u8] {
        &self.head.meta
    }

    /// Returns the value of the first metadata pair matching `key`.
    pub fn find_meta(&self, key: &str) -> Option<&[u8]> {
        MetaPairs::new(&self.head.meta)
            .map_while(Result::ok)
            .find_map(|(pair_key, value)| (pair_key == key.as_bytes()).then_some(value))
    }

    /// Remote IP address of the client connection.
    pub fn peer_ip(&self) -> IpAddr {
        self.head.peer_ip
    }

    /// Whether the client sent the request in 0-RTT early data, which an on-path attacker can replay.
    pub fn is_0rtt(&self) -> bool {
        self.head.is_0rtt
    }
}

/// The answer of a handler, sent as `OUTCOME_OK` with its content type, code, and body (up to 16 MiB).
#[derive(Debug)]
pub struct Reply {
    content_type: u16,
    code: u32,
    body: Bytes,
    is_retry: bool,
}

impl Reply {
    /// Creates an `OUTCOME_OK` reply with `content_type`, application code `0`, and `body`.
    pub fn new(content_type: u16, body: impl Into<Bytes>) -> Self {
        Self {
            content_type,
            code: 0,
            body: body.into(),
            is_retry: false,
        }
    }

    /// Creates an `OUTCOME_OK` reply carrying `CONTENT_BYTES` payload `body` and code `0`.
    pub fn bytes(body: impl Into<Bytes>) -> Self {
        Self::new(CONTENT_BYTES, body)
    }

    /// Creates an `OUTCOME_OK` reply carrying `CONTENT_UTF8` text `body` and code `0`.
    pub fn text(body: impl Into<String>) -> Self {
        Self::new(CONTENT_UTF8, body.into())
    }

    /// Sets the 32-bit application status `code` returned in the response header.
    pub fn with_code(mut self, code: u32) -> Self {
        self.code = code;
        self
    }

    /// Asks the client to send the request again once the handshake completes. On a request that was not 0-RTT the
    /// client reads it as a protocol error.
    pub fn retry_1rtt() -> Self {
        Self {
            is_retry: true,
            ..Self::bytes(Bytes::new())
        }
    }
}

/// The error of a handler, sent as `OUTCOME_APP_ERROR` with its code and an optional body (up to 16 MiB).
#[derive(Debug)]
pub struct AppError {
    content_type: u16,
    code: u32,
    body: Bytes,
}

impl AppError {
    /// Creates an `OUTCOME_APP_ERROR` response with application status `code` and an empty body.
    pub fn new(code: u32) -> Self {
        Self {
            content_type: CONTENT_BYTES,
            code,
            body: Bytes::new(),
        }
    }

    /// Attaches a `content_type` payload `body` (up to 16 MiB) to this application error.
    pub fn with_body(mut self, content_type: u16, body: impl Into<Bytes>) -> Self {
        self.content_type = content_type;
        self.body = body.into();
        self
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "app error {}", self.code)
    }
}

impl Error for AppError {}

pub(crate) struct RouteMatch {
    handler: RouteHandler,
    params: Vec<ParamSpan>,
    route_bound: Arc<RouteBound>,
}

impl RouteMatch {
    pub(crate) fn route_bound(&self) -> &Arc<RouteBound> {
        &self.route_bound
    }
}

/// The reply bound of one route, which rises with its largest reply and which every ask of the route reads live.
pub(crate) struct RouteBound {
    op: CallOp,
    pattern: Box<str>,
    bytes: AtomicUsize,
}

impl RouteBound {
    pub(crate) fn bytes(&self) -> usize {
        self.bytes.load(Ordering::SeqCst)
    }

    pub(crate) fn raise(&self, len: usize) -> Option<usize> {
        let bucket = len
            .next_power_of_two()
            .clamp(STATIC_CHUNK_BYTES, MAX_SQE_RECV_BYTES as usize);
        (self.bytes.fetch_max(bucket, Ordering::SeqCst) < bucket).then_some(bucket)
    }
}

/// A complete request to a route that waits for its gate, with its bytes in `guard` as waiting bytes.
pub(crate) struct ReadyRouterRequest {
    pub(crate) head: RequestHead,
    pub(crate) route: RouteMatch,
    pub(crate) body: Bytes,
    pub(crate) guard: MemoryGuard,
}

impl ReadyRouterRequest {
    /// Hands the start to the router threads once it passed its gate, which takes its bytes out of the waiting bytes.
    /// The job counts in `jobs_out` until its completion is handled or a cancel takes it before a router thread does.
    pub(crate) fn into_job(
        mut self,
        exchange_id: ExchangeId,
        slot: RouterJobSlot,
        jobs_out: &Arc<AtomicUsize>,
    ) -> (RouterJob, LeaseHandle) {
        self.guard.pass_gate();
        let lease = Arc::new(JobLease(AtomicU8::new(JOB_QUEUED)));
        let job = RouterJob {
            exchange_id,
            lease: lease.clone(),
            handler: self.route.handler,
            request: Request {
                head: self.head,
                params: self.route.params,
                body: self.body,
            },
            guard: self.guard,
            route_bound: self.route.route_bound,
            slot,
        };
        jobs_out.fetch_add(1, Ordering::Relaxed);
        let handle = LeaseHandle {
            lease,
            jobs_out: jobs_out.clone(),
        };
        (job, handle)
    }
}

/// A job on its way to a router thread, which carries the memory of its request and its job slot.
#[rustfmt::skip]
pub(crate) struct RouterJob {
    exchange_id : ExchangeId,
    lease       : Arc<JobLease>,
    handler     : RouteHandler,
    request     : Request,
    guard       : MemoryGuard,
    route_bound : Arc<RouteBound>,
    slot        : RouterJobSlot,
}

impl RouterJob {
    /// Takes the job on a router thread, or drops it with its memory and its job slot when the I/O thread cancelled it
    /// while it was queued, so its handler does not run.
    pub(crate) fn start(self) -> Option<StartedJob> {
        self.lease.try_move(JOB_QUEUED, JOB_RUNNING).then_some(StartedJob(self))
    }
}

/// A job that a router thread took, which a `STOP` on the I/O thread cannot cancel any more.
pub(crate) struct StartedJob(RouterJob);

impl StartedJob {
    /// Runs the handler and takes its reply out of the reservation of the job slot, so the reply is counted before the
    /// memory of its request and its job slot go. A reply past the reservation raises the bound of its route. The
    /// writer of a stream sends its `StreamReady` through `ready`.
    pub(crate) fn run(self, now: Instant, ready: &CompletionSender) -> Completion {
        let Self(mut job) = self;
        let ran = match &job.handler {
            RouteHandler::Unary(handler) => {
                run_handler(|| handler(&job.request)).map(|result| build_outcome(result, job.request.is_0rtt()))
            }
            RouteHandler::Stream { content_type, handler } => {
                let (writer, feed) = open_stream(job.guard.split_off(0), job.exchange_id, ready.clone());
                run_handler(|| handler(&job.request, writer)).map(|result| match result {
                    Ok(()) => BodyOutcome::Stream {
                        content_type: *content_type,
                        feed,
                    },
                    Err(error) => build_outcome(Err(error), false),
                })
            }
        };
        let record_failure = |kind, error| {
            let route = format!(
                "{} {}{}",
                job.route_bound.op.label(),
                job.route_bound.pattern,
                format_app_suffix(&job.request.head.slug)
            );
            job.guard.shared().record_failure(kind, route, error, now);
        };
        let outcome = match ran {
            Ok(BodyOutcome::Failed(TRANSPORT_ERR_OVERSIZED)) => {
                let error = format!("reply exceeds {MAX_SQE_RECV_BYTES} bytes");
                record_failure(FailureKind::Oversized, error);
                BodyOutcome::Failed(TRANSPORT_ERR_OVERSIZED)
            }
            Ok(BodyOutcome::Failed(TRANSPORT_ERR_PROTOCOL_ERROR)) => {
                let error = "requested 1-RTT retry on a 1-RTT request".to_owned();
                record_failure(FailureKind::Retry, error);
                BodyOutcome::Failed(TRANSPORT_ERR_PROTOCOL_ERROR)
            }
            Ok(outcome) => outcome,
            Err(text) => {
                record_failure(FailureKind::Panic, format!("panicked, {text}"));
                BodyOutcome::Failed(TRANSPORT_ERR_UPSTREAM_UNAVAILABLE)
            }
        };
        let reply = job.slot.take_reply(outcome.chunk_len());
        if reply.len() > job.slot.bound()
            && let Some(bound) = job.route_bound.raise(reply.len())
        {
            job.guard.shared().record_bound_rise(
                &job.request.head.slug,
                job.route_bound.op.label(),
                &job.route_bound.pattern,
                bound,
                now,
            );
        }
        let RouterJob {
            exchange_id,
            request,
            guard,
            slot,
            ..
        } = job;
        drop(request);
        drop(guard);
        drop(slot);
        Completion::Router {
            exchange_id,
            outcome,
            reply,
        }
    }
}

/// The hold of the I/O thread on a job it handed to the router threads. Dropping it cancels a job still queued.
pub(crate) struct LeaseHandle {
    lease: Arc<JobLease>,
    jobs_out: Arc<AtomicUsize>,
}

impl LeaseHandle {
    /// Moves a queued job to cancelled, so the router thread drops it without running its handler and without a
    /// completion, and takes it out of the jobs out of its I/O thread. Returns `false` when the handler already runs
    /// and the stream waits for its completion.
    pub(crate) fn try_cancel(&self) -> bool {
        let is_cancelled = self.lease.try_move(JOB_QUEUED, JOB_CANCELLED);
        if is_cancelled {
            let out = self.jobs_out.fetch_sub(1, Ordering::Relaxed);
            debug_assert!(out > 0, "a cancel without a job out");
        }
        is_cancelled
    }
}

impl Drop for LeaseHandle {
    fn drop(&mut self) {
        self.try_cancel();
    }
}

/// Installs the panic hook of the router threads once per process. A panic inside a handler keeps its text and
/// location for the summary and stays silent on stderr, and every other panic reaches the hook it found.
pub(crate) fn install_panic_hook() {
    PANIC_HOOK.call_once(|| {
        let print_panic = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if !RUNS_HANDLER.get() {
                print_panic(info);
                return;
            }
            let message = info.payload_as_str().unwrap_or("a panic without a text");
            let mut text = message[..message.floor_char_boundary(MAX_PANIC_MESSAGE_BYTES)].to_owned();
            if text.len() < message.len() {
                text.push_str("...");
            }
            if let Some(location) = info.location() {
                let _ = write!(text, " at {}:{}", location.file(), location.line());
            }
            HANDLER_PANIC.set(Some(text));
        }));
    });
}

thread_local! {
    static RUNS_HANDLER: Cell<bool> = const { Cell::new(false) };
    static HANDLER_PANIC: RefCell<Option<String>> = const { RefCell::new(None) };
}

static PANIC_HOOK: Once = Once::new();

struct JobLease(AtomicU8);

impl JobLease {
    fn try_move(&self, from: u8, to: u8) -> bool {
        self.0
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

struct Route {
    segments: Vec<Segment>,
    handler: RouteHandler,
    route_bound: Arc<RouteBound>,
}

impl Route {
    /// Matches the segments of a path and returns the rank of the match, one kind per segment in order.
    fn match_path(&self, path_len: usize, parts: &[PathPart<'_>]) -> Option<(Vec<u8>, RouteMatch)> {
        let mut rank = Vec::with_capacity(self.segments.len());
        let mut params = Vec::new();
        for (index, segment) in self.segments.iter().enumerate() {
            match segment {
                Segment::Static(name) => {
                    if parts.get(index)?.text != &**name {
                        return None;
                    }
                    rank.push(0);
                }
                Segment::Param(name) => {
                    let part = parts.get(index)?;
                    if part.text.is_empty() {
                        return None;
                    }
                    params.push(ParamSpan {
                        name: name.clone(),
                        start: part.start,
                        end: part.start + part.text.len(),
                    });
                    rank.push(1);
                }
                Segment::Rest(name) => {
                    let start = parts.get(index).map_or(path_len, |part| part.start);
                    params.push(ParamSpan {
                        name: name.clone(),
                        start,
                        end: path_len,
                    });
                    rank.push(2);
                    return Some((rank, self.build_match(params)));
                }
            }
        }
        (parts.len() == self.segments.len()).then(|| (rank, self.build_match(params)))
    }

    fn build_match(&self, params: Vec<ParamSpan>) -> RouteMatch {
        RouteMatch {
            handler: self.handler.clone(),
            params,
            route_bound: self.route_bound.clone(),
        }
    }
}

type Handler = dyn Fn(&Request) -> Result<Reply, AppError> + Send + Sync;
type StreamHandler = dyn Fn(&Request, StreamWriter) -> Result<(), AppError> + Send + Sync;

#[derive(Clone)]
enum RouteHandler {
    Unary(Arc<Handler>),
    Stream {
        content_type: u16,
        handler: Arc<StreamHandler>,
    },
}

enum Segment {
    Static(Box<str>),
    Param(Arc<str>),
    Rest(Arc<str>),
}

struct ParamSpan {
    name: Arc<str>,
    start: usize,
    end: usize,
}

struct PathPart<'a> {
    start: usize,
    text: &'a str,
}

fn parse_pattern(pattern: &str) -> Result<Vec<Segment>, String> {
    let Some(rest) = pattern.strip_prefix('/') else {
        return Err(format!("the route pattern '{pattern}' does not start with '/'"));
    };
    if rest.is_empty() {
        return Ok(Vec::new());
    }
    let parts: Vec<&str> = rest.split('/').collect();
    let mut segments = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        if matches!(*part, "" | ":" | "*") {
            return Err(format!("the route pattern '{pattern}' has an empty segment"));
        }
        let segment = if let Some(name) = part.strip_prefix(':') {
            Segment::Param(name.into())
        } else if let Some(name) = part.strip_prefix('*') {
            if index + 1 != parts.len() {
                return Err(format!(
                    "the route pattern '{pattern}' has *{name} before its last segment"
                ));
            }
            Segment::Rest(name.into())
        } else {
            Segment::Static((*part).into())
        };
        segments.push(segment);
    }
    Ok(segments)
}

fn split_route(route: &str) -> (&str, &str) {
    route.split_once('?').unwrap_or((route, ""))
}

fn split_path(path: &str) -> Vec<PathPart<'_>> {
    let rest = path.strip_prefix('/').unwrap_or(path);
    if rest.is_empty() {
        return Vec::new();
    }
    let mut start = path.len() - rest.len();
    rest.split('/')
        .map(|text| {
            let part = PathPart { start, text };
            start += text.len() + 1;
            part
        })
        .collect()
}

fn decode_component(raw: &str) -> Cow<'_, str> {
    if !raw.contains('%') {
        return Cow::Borrowed(raw);
    }
    let mut out = vec![0; raw.len()];
    let decoded = decode_percent(raw, &mut out).unwrap_or_default();
    Cow::Owned(String::from_utf8_lossy(decoded).into_owned())
}

fn run_handler<T>(call: impl FnOnce() -> T) -> Result<T, String> {
    RUNS_HANDLER.set(true);
    let result = panic::catch_unwind(AssertUnwindSafe(call));
    RUNS_HANDLER.set(false);
    result.map_err(|_| HANDLER_PANIC.take().unwrap_or_else(|| "a handler panicked".to_owned()))
}

fn build_outcome(result: Result<Reply, AppError>, is_0rtt: bool) -> BodyOutcome {
    let (outcome, content_type, code, body) = match result {
        Ok(reply) if reply.is_retry => {
            if !is_0rtt {
                return BodyOutcome::Failed(TRANSPORT_ERR_PROTOCOL_ERROR);
            }
            (OUTCOME_RETRY_1RTT, 0, 0, Bytes::new())
        }
        Ok(reply) => (OUTCOME_OK, reply.content_type, reply.code, reply.body),
        Err(error) => (OUTCOME_APP_ERROR, error.content_type, error.code, error.body),
    };
    if body.len() > MAX_SQE_RECV_BYTES as usize {
        return BodyOutcome::Failed(TRANSPORT_ERR_OVERSIZED);
    }
    BodyOutcome::Head {
        outcome,
        content_type,
        code,
        total_len: body.len() as u32,
        chunk: body,
        next: None,
    }
}

#[cfg(test)]
impl RouteBound {
    /// The bound of a `QUERY` route of `bytes`, for the rows of the lines that run without a router.
    pub(crate) fn new(bytes: usize) -> Arc<Self> {
        Arc::new(Self {
            op: CallOp::Query,
            pattern: "/".into(),
            bytes: AtomicUsize::new(bytes),
        })
    }
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
