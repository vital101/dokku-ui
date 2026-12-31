// Static contract tests for the in-flight busy controller (see
// static/js/busy.js). These guard the JS wiring that the browser runs: the htmx
// lifecycle hooks, the job-lock hand-off to the SSE stream, and the promise
// locks that plain form scans cannot see. They read the shipped sources, so a
// regression in any of the four scripts fails `make test`.

const BUSY_JS: &str = include_str!("../static/js/busy.js");
const ACTIONS_JS: &str = include_str!("../static/js/actions.js");
const LOGS_JS: &str = include_str!("../static/js/logs.js");
const TOASTS_JS: &str = include_str!("../static/js/toasts.js");

#[test]
fn busy_js_wires_every_async_lifecycle() {
    // htmx requests, SSE jobs, native submits, keyboard activation and promise
    // locks all live in the busy controller, with the run hand-off published on
    // the swap (htmx fires afterSwap before afterRequest).
    for needle in [
        "htmx:beforeRequest",
        "htmx:afterSwap",
        "htmx:afterRequest",
        "htmx:sendError",
        "htmx:responseError",
        "data-busy-disabled",
        "aria-disabled",
        "tabindex",
        "KEEP_ENABLED",
        "pendingJobs.push(id)",
        "lockAndReleaseOn",
    ] {
        assert!(BUSY_JS.contains(needle), "busy.js is missing {needle}");
    }
    // The job lock survives the request only while actions.js holds it.
    assert!(
        BUSY_JS.contains("token.job && token.claimed"),
        "busy.js must release a job request that never became a run"
    );
    // A stale pending id (its token already released) must be skipped rather
    // than steal the next job's hand-off and unlock it early.
    assert!(
        BUSY_JS.contains("!tokens.has(id)"),
        "claimJobToken must skip released tokens"
    );
}

#[test]
fn busy_js_locks_only_requests_the_user_started() {
    // htmx.ajax() panel refreshes, hx-trigger="load" / "every N" / "revealed"
    // requests have no trusted triggering event. Locking them would dim whole
    // panels on every toast poll and disable a panel's controls for a
    // programmatic refresh, so the controller must skip them.
    assert!(
        BUSY_JS.contains("detail.requestConfig && detail.requestConfig.triggeringEvent"),
        "busy.js must read htmx's triggeringEvent before locking"
    );
    assert!(
        BUSY_JS.contains("isTrusted"),
        "only trusted (user-initiated) events may lock a group"
    );
    // The ring replaces a button's label, so it is only drawn where a label
    // exists to hide: never painted over a plain button's text.
    assert!(
        BUSY_JS.contains(":scope > .app-action-label"),
        "the spinner is limited to controls carrying .app-action-label"
    );
    // A form trigger is a group root, not a control: marking it locked would
    // dim its text fields and make the keydown guard swallow Space/Enter in
    // them. The keydown guard only acts on locked controls.
    assert!(
        BUSY_JS.contains(r#"trigger.tagName !== "FORM""#),
        "the trigger form must not be added to the locked controls"
    );
    assert!(
        BUSY_JS.contains("if (!el || !el.matches(CONTROLS)) return;"),
        "the keydown guard must not block text entry inside a locked container"
    );
}

#[test]
fn actions_js_claims_the_job_lock_and_releases_on_stream_done() {
    assert!(
        ACTIONS_JS.contains("busy.claimJobToken()"),
        "actions.js must take the job lock when a run fragment lands"
    );
    assert!(
        ACTIONS_JS.contains("busy.release(record.token)"),
        "actions.js must release the job lock when the stream reports the outcome"
    );
    // The copy button locks itself, never the toolbar it happens to sit in.
    assert!(
        ACTIONS_JS.contains("busy.lock(button, { group: button })"),
        "copy must lock only the copy button"
    );
    // A finished run record must be dropped so its run element and log text
    // are not retained for the lifetime of the page.
    assert!(
        ACTIONS_JS.contains("delete runs[url]"),
        "actions.js must release the finished run record"
    );
}

#[test]
fn log_stream_locks_the_opening_control() {
    assert!(
        LOGS_JS.contains("busy.lock(openingTrigger)"),
        "logs.js must lock the control that opens the stream"
    );
    assert!(
        LOGS_JS.contains("busy.release(openingToken)"),
        "logs.js must release the lock when the stream opens"
    );
    // An unreachable endpoint never fires `open`, so a fallback timer unlocks
    // the group instead of leaving it dead until the host comes back.
    assert!(
        LOGS_JS.contains("window.setTimeout(releaseOpening, OPEN_FALLBACK_MS)"),
        "logs.js must fall back on a timer when the stream never opens"
    );
}

#[test]
fn toast_rows_are_htmx_processed() {
    // htmx binds swapped rows only after its settle window, so processing each
    // row once keeps Dismiss an htmx request (no native-POST navigation).
    assert!(
        TOASTS_JS.contains("window.htmx.process(row)"),
        "toasts.js must bind the swapped-in toast row"
    );
    // htmx reports a transport failure (connection dropped, abort, timeout)
    // without the `failed` flag, so a Dismiss that never reached the server
    // must be recovered from the send/abort/timeout events, not afterRequest.
    for needle in ["htmx:sendError", "htmx:sendAbort", "htmx:timeout"] {
        assert!(
            TOASTS_JS.contains(needle),
            "toasts.js must re-arm Dismiss after {needle}"
        );
    }
    // htmx re-dispatches afterRequest on the surviving ancestor once the tray
    // swap detaches the ack form, so the success cleanup must match the xhr
    // recorded at beforeRequest rather than detail.elt.
    assert!(
        TOASTS_JS.contains("state.xhr = detail.xhr"),
        "toasts.js must record the Dismiss request xhr"
    );
    assert!(
        TOASTS_JS.contains("states[stateId].xhr === xhr"),
        "toasts.js must match the retargeted afterRequest by xhr"
    );
}
