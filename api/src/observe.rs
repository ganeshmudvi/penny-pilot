//! What the running app says about itself: logs, traces and metrics.
//!
//! Logs go to standard output, one line per event, as JSON with LOG_FORMAT=json. Every request gets a line and an id,
//! which is also in the answer's X-Request-Id. Traces and metrics go to an OpenTelemetry collector when
//! OTEL_EXPORTER_OTLP_ENDPOINT is set.
//!
//! None of it may name people's things: routes appear as patterns, queries as SQL without values, people as ids.

use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

use axum::{
    extract::{MatchedPath, Request},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use opentelemetry::{
    global,
    metrics::Histogram,
    propagation::Extractor,
    trace::{TraceContextExt, TracerProvider},
    KeyValue,
};
use opentelemetry_sdk::{
    metrics::SdkMeterProvider, propagation::TraceContextPropagator, trace::SdkTracerProvider,
    Resource,
};
use tracing::{field::Empty, Instrument, Span};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Layer};
use uuid::Uuid;

const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
/// A request slower than this is logged as a warning.
const SLOW: Duration = Duration::from_secs(2);

/// Kept until the end, so that what is still in memory gets sent.
#[derive(Default)]
pub struct Telemetry {
    traces: Option<SdkTracerProvider>,
    metrics: Option<SdkMeterProvider>,
}

fn exporting() -> bool {
    std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT").is_ok_and(|v| !v.trim().is_empty())
}

pub fn start() -> Telemetry {
    let json = match std::env::var("LOG_FORMAT").unwrap_or_default().trim() {
        "" | "text" => false,
        "json" => true,
        other => panic!("LOG_FORMAT must be text or json, not {other:?}"),
    };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    let lines = tracing_subscriber::fmt::layer();
    let lines = if json {
        lines
            .json()
            .flatten_event(true)
            .with_span_list(false)
            .with_filter(filter)
            .boxed()
    } else {
        lines.with_filter(filter).boxed()
    };

    let mut telemetry = Telemetry::default();
    let spans = exporting().then(|| {
        let resource = Resource::builder()
            .with_service_name(
                std::env::var("OTEL_SERVICE_NAME")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .unwrap_or_else(|| "penny-pilot-api".into()),
            )
            .with_attributes([
                KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
                // Docker names each container's host differently, so this tells copies apart.
                KeyValue::new(
                    "service.instance.id",
                    std::env::var("HOSTNAME").unwrap_or_else(|_| Uuid::new_v4().to_string()),
                ),
            ])
            .build();
        let to_traces = opentelemetry_otlp::SpanExporter::builder()
            .with_http()
            .build()
            .expect("OTEL_EXPORTER_OTLP_ENDPOINT must be an address like http://collector:4318");
        let traces = SdkTracerProvider::builder()
            .with_batch_exporter(to_traces)
            .with_resource(resource.clone())
            .build();
        let to_metrics = opentelemetry_otlp::MetricExporter::builder()
            .with_http()
            .build()
            .expect("OTEL_EXPORTER_OTLP_ENDPOINT must be an address like http://collector:4318");
        let metrics = SdkMeterProvider::builder()
            .with_periodic_exporter(to_metrics)
            .with_resource(resource)
            .build();
        global::set_text_map_propagator(TraceContextPropagator::new());
        global::set_meter_provider(metrics.clone());
        let tracer = traces.tracer("penny-pilot");
        telemetry = Telemetry {
            traces: Some(traces),
            metrics: Some(metrics),
        };
        // Queries show up as events with their SQL and duration. The exporter's own traffic must not, or it would
        // report on itself for ever.
        tracing_opentelemetry::layer()
            .with_tracer(tracer)
            .with_filter(EnvFilter::new(
            "info,sqlx::query=debug,opentelemetry=off,hyper=off,hyper_util=off,reqwest=off,h2=off",
        ))
    });
    tracing_subscriber::registry()
        .with(lines)
        .with(spans)
        .init();

    // A panic is logged like everything else, with the request it belongs to.
    std::panic::set_hook(Box::new(|p| {
        let what = p
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let at = p.location().map(|l| l.to_string()).unwrap_or_default();
        tracing::error!(at, "panic: {what}");
    }));
    telemetry
}

impl Telemetry {
    pub async fn stop(self) {
        // Blocks while it sends.
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(t) = self.traces {
                let _ = t.shutdown();
            }
            if let Some(m) = self.metrics {
                let _ = m.shutdown();
            }
        })
        .await;
    }
}

fn durations() -> &'static Histogram<f64> {
    static H: OnceLock<Histogram<f64>> = OnceLock::new();
    H.get_or_init(|| {
        global::meter("penny-pilot")
            .f64_histogram("http.server.request.duration")
            .with_unit("s")
            .with_boundaries(
                crate::latency::BANDS
                    .iter()
                    .map(|ms| f64::from(*ms) / 1000.0)
                    .collect(),
            )
            .build()
    })
}

struct Headers<'a>(&'a HeaderMap);

impl Extractor for Headers<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(|v| v.to_str().ok())
    }
    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(|k| k.as_str()).collect()
    }
}

/// The id given by the load balancer, if it looks like one, or a new one.
fn request_id(headers: &HeaderMap) -> String {
    headers
        .get(REQUEST_ID)
        .and_then(|v| v.to_str().ok())
        .filter(|v| (8..=64).contains(&v.len()))
        .filter(|v| v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .map_or_else(|| Uuid::new_v4().to_string(), str::to_string)
}

/// Around every request: times it, logs it and traces it.
pub async fn request(req: Request, next: Next) -> Response {
    if matches!(req.uri().path(), "/health" | "/ready") {
        return next.run(req).await;
    }
    let started = Instant::now();
    let method = req.method().clone();
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map_or("(no such page)", |p| p.as_str())
        .to_string();
    let id = request_id(req.headers());
    let span = tracing::info_span!(
        "request",
        otel.name = format!("{method} {route}"),
        otel.kind = "server",
        otel.status_code = Empty,
        http.request.method = %method,
        http.route = route,
        http.response.status_code = Empty,
        request_id = id,
        user = Empty,
        trace_id = Empty,
    );
    if exporting() {
        let parent = global::get_text_map_propagator(|p| p.extract(&Headers(req.headers())));
        let _ = span.set_parent(parent);
        let trace = span.context().span().span_context().trace_id();
        span.record("trace_id", trace.to_string());
    }

    let mut res = next.run(req).instrument(span.clone()).await;

    let took = started.elapsed();
    let ms = took.as_millis() as u64;
    let status = res.status();
    let failed = status.is_server_error();
    span.record("http.response.status_code", status.as_u16());
    if failed {
        span.record("otel.status_code", "ERROR");
        tracing::error!(parent: &span, ms, status = status.as_u16(), "request failed");
    } else if took > SLOW {
        tracing::warn!(parent: &span, ms, status = status.as_u16(), "slow request");
    } else {
        tracing::info!(parent: &span, ms, status = status.as_u16(), "request");
    }
    durations().record(
        took.as_secs_f64(),
        &[
            KeyValue::new("http.request.method", method.to_string()),
            KeyValue::new("http.route", route.clone()),
            KeyValue::new("http.response.status_code", i64::from(status.as_u16())),
        ],
    );
    crate::latency::note(format!("{method} {route}"), ms, failed);
    if let Ok(v) = HeaderValue::from_str(&id) {
        res.headers_mut().insert(REQUEST_ID, v);
    }
    res
}

/// Notes whom the current request is for.
pub fn is_from(user: Uuid) {
    Span::current().record("user", user.to_string());
}

/// The answer to a request whose handler panicked. (The panic itself is logged by the hook above.)
pub fn panicked(_: Box<dyn std::any::Any + Send>) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({ "error": { "code": "internal",
            "message": "Something went wrong on our side. Please try again in a moment." } })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plausible_request_ids_are_taken_over() {
        let id = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(REQUEST_ID, HeaderValue::from_str(v).unwrap());
            request_id(&h)
        };
        assert_eq!(id("1f0c-abc-123456"), "1f0c-abc-123456");
        for v in [
            "short",
            "has spaces in it",
            "\"},{\"a\":\"b",
            &"x".repeat(65),
        ] {
            assert_ne!(id(v), v);
            assert_eq!(id(v).len(), 36);
        }
    }
}
