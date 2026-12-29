use std::future::Future;
use tokio::task::JoinHandle;

tokio::task_local! {
    pub static TRACE_ID: String;
}

/// Returns the `trace_id` bound to the current Tokio task, if any.
pub fn current_trace_id() -> Option<String> {
    TRACE_ID.try_with(|tid| tid.clone()).ok()
}

/// Runs `fut` with `trace_id` bound to the task-local context.
/// All downstream Rubbo RPC calls inside `fut` will automatically inherit and propagate it.
pub async fn with_trace_id<F>(trace_id: impl Into<String>, fut: F) -> F::Output
where
    F: Future,
{
    TRACE_ID.scope(trace_id.into(), fut).await
}

/// Runs `fut` with a trace ID extracted from a W3C `traceparent` header
/// (`00-<32-hex-trace-id>-<16-hex-parent-id>-<2-hex-flags>`).
/// Falls back to generating a new UUID v4 if the header is invalid.
pub async fn with_traceparent<F>(traceparent: &str, fut: F) -> F::Output
where
    F: Future,
{
    let tid = parse_traceparent(traceparent)
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    TRACE_ID.scope(tid, fut).await
}

/// Spawns a Tokio task that inherits the current task's `trace_id` (if present).
pub fn spawn_traced<F>(fut: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    if let Some(tid) = current_trace_id() {
        tokio::spawn(TRACE_ID.scope(tid, fut))
    } else {
        tokio::spawn(fut)
    }
}

/// Parses a W3C `traceparent` header (`version-trace_id-parent_id-trace_flags`)
/// and returns the 32-char lowercase hex `trace_id` if valid.
pub fn parse_traceparent(header: &str) -> Option<String> {
    let mut parts = header.trim().split('-');
    let version = parts.next()?;
    let trace_id = parts.next()?;
    let parent_id = parts.next()?;
    let flags = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    if version.len() != 2 || version == "ff" || !version.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if trace_id.len() != 32
        || !trace_id.bytes().all(|b| b.is_ascii_hexdigit())
        || trace_id.bytes().all(|b| b == b'0')
    {
        return None;
    }
    if parent_id.len() != 16
        || !parent_id.bytes().all(|b| b.is_ascii_hexdigit())
        || parent_id.bytes().all(|b| b == b'0')
    {
        return None;
    }
    if flags.len() != 2 || !flags.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }

    Some(trace_id.to_ascii_lowercase())
}

/// Formats a W3C `traceparent` header from a 32-hex trace ID or UUID string.
/// Returns `None` if `trace_id` cannot be normalized to a valid 32-hex trace ID.
pub fn format_traceparent(trace_id: &str) -> Option<String> {
    let normalized: String = trace_id
        .chars()
        .filter(|&c| c != '-')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if normalized.len() != 32
        || !normalized.bytes().all(|b| b.is_ascii_hexdigit())
        || normalized.bytes().all(|b| b == b'0')
    {
        return None;
    }
    let span_uuid = uuid::Uuid::new_v4();
    let span_bytes = span_uuid.as_bytes();
    let parent_id = format!(
        "{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        span_bytes[0],
        span_bytes[1],
        span_bytes[2],
        span_bytes[3],
        span_bytes[4],
        span_bytes[5],
        span_bytes[6],
        span_bytes[7]
    );
    Some(format!("00-{}-{}-01", normalized, parent_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_and_format_traceparent() {
        let valid = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        assert_eq!(
            parse_traceparent(valid).as_deref(),
            Some("4bf92f3577b34da6a3ce929d0e0e4736")
        );

        // Invalid: all-zero trace_id or bad version
        assert!(parse_traceparent("00-00000000000000000000000000000000-00f067aa0ba902b7-01").is_none());
        assert!(parse_traceparent("ff-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01").is_none());
        assert!(parse_traceparent("invalid").is_none());

        // Format from UUID
        let uuid_str = "4bf92f35-77b3-4da6-a3ce-929d0e0e4736";
        let formatted = format_traceparent(uuid_str).unwrap();
        assert_eq!(
            parse_traceparent(&formatted).as_deref(),
            Some("4bf92f3577b34da6a3ce929d0e0e4736")
        );
    }

    #[tokio::test]
    async fn test_with_trace_id_and_spawn_traced() {
        assert_eq!(current_trace_id(), None);

        let child_tid = with_trace_id("trace-abc-123", async {
            assert_eq!(current_trace_id().as_deref(), Some("trace-abc-123"));
            spawn_traced(async { current_trace_id() }).await.unwrap()
        })
        .await;

        assert_eq!(child_tid.as_deref(), Some("trace-abc-123"));
        assert_eq!(current_trace_id(), None);
    }
}
