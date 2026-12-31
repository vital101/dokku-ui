// Auto-dismiss completed toast tray rows after 3 seconds (see
// templates/partials/toasts.html). Timers are keyed by run id so the tray's
// 5-second htmx refresh does not restart them. Dismissal still goes through
// the CSRF-protected ack endpoint, so it is durable across reloads and tabs.
//
// The ack state per run id is shared by the auto-ack fetch and the Dismiss
// button: whichever starts first marks the run as acking, and the row's
// Dismiss button stays disabled across tray refreshes until the ack lands (or
// fails, which re-enables it for a retry). One run id never gets two acks.
(function () {
  "use strict";

  var DISPLAY_MS = 3000;
  var RETRY_MS = 5000;
  var EXIT_FALLBACK_MS = 300;
  var tray = document.getElementById("toast-tray");
  if (!tray) return;

  // run id -> { phase: "scheduled" | "acking", timer: number | null }
  var states = Object.create(null);
  // Run ids acknowledged in this page. A poll response that was in flight
  // before the ack must not briefly bring the toast back.
  var dismissed = Object.create(null);

  function isTerminal(row) {
    var state = row.getAttribute("data-toast-state");
    return state === "succeeded" || state === "failed";
  }

  function findRow(id) {
    var rows = tray.querySelectorAll("[data-toast-run-id]");
    for (var i = 0; i < rows.length; i++) {
      if (rows[i].getAttribute("data-toast-run-id") === id) return rows[i];
    }
    return null;
  }

  // htmx processes swapped rows only after its ~20ms settle, so a Dismiss
  // clicked in that window falls through to the native POST and navigates to
  // the ack endpoint. Processing each row once closes that window, and htmx's
  // init hash makes the extra call idempotent. It also lets busy.js lock the
  // form while the ack is in flight.
  function processRow(row) {
    if (!window.htmx) return;
    if (row.getAttribute("data-htmx-processed") === "yes") return;
    row.setAttribute("data-htmx-processed", "yes");
    window.htmx.process(row);
  }

  function removeRow(row) {
    var parent = row.parentNode;
    if (!parent) return;
    parent.removeChild(row);
    if (
      parent !== tray &&
      parent.parentNode === tray &&
      parent.children.length === 0
    ) {
      tray.removeChild(parent);
    }
  }

  // A tray refresh re-renders the row, so the button state is re-applied on
  // every render rather than stored in the element.
  function setAckDisabled(id, disabled) {
    var row = findRow(id);
    if (!row) return;
    var button = row.querySelector("form[data-toast-ack] button[type=\"submit\"]");
    if (button) button.disabled = disabled;
  }

  function forget(id) {
    var state = states[id];
    if (!state) return;
    if (state.timer) window.clearTimeout(state.timer);
    delete states[id];
  }

  function schedule(id, delay) {
    var state = states[id] || (states[id] = {});
    if (state.timer) window.clearTimeout(state.timer);
    state.phase = "scheduled";
    setAckDisabled(id, false);
    state.timer = window.setTimeout(function () {
      state.timer = null;
      beginAck(id);
    }, delay);
  }

  function leave(id) {
    var row = findRow(id);
    if (!row) return;
    if (
      window.matchMedia &&
      window.matchMedia("(prefers-reduced-motion: reduce)").matches
    ) {
      removeRow(row);
      return;
    }
    row.setAttribute("data-toast-leaving", "");
    var finished = false;
    function finish() {
      if (finished) return;
      finished = true;
      row.removeEventListener("animationend", finish);
      removeRow(row);
    }
    row.addEventListener("animationend", finish);
    window.setTimeout(finish, EXIT_FALLBACK_MS);
  }

  function beginAck(id) {
    if (dismissed[id]) return;
    var row = findRow(id);
    var form = row ? row.querySelector("form[data-toast-ack]") : null;
    if (!form) {
      // Another tab or the Dismiss button already cleared it.
      forget(id);
      return;
    }
    var state = states[id] || (states[id] = {});
    if (state.phase === "acking") return;
    state.phase = "acking";
    setAckDisabled(id, true);
    var action = form.getAttribute("action") || form.getAttribute("hx-post");
    // The ack extractor reads an application/x-www-form-urlencoded body, not
    // multipart FormData.
    var body = new URLSearchParams();
    new FormData(form).forEach(function (value, key) {
      body.append(key, value);
    });
    fetch(action, {
      method: "POST",
      body: body,
      credentials: "same-origin",
      headers: { "HX-Request": "true" },
    })
      .then(function (response) {
        if (!response.ok) throw new Error("toast ack failed: " + response.status);
        dismissed[id] = true;
        delete states[id];
        leave(id);
      })
      .catch(function () {
        if (dismissed[id]) return;
        // Keep the toast visible if the ack failed; try again later.
        schedule(id, RETRY_MS);
      });
  }

  // Dismiss is an htmx POST on the same endpoint: take the shared ack state so
  // the auto-ack timer skips, and keep the button disabled while it is in
  // flight. htmx's own beforeRequest lock already disables the button, and the
  // shared state re-applies it whenever the tray refreshes the row.
  tray.addEventListener(
    "submit",
    function (event) {
      var form = event.target;
      if (!form.matches || !form.matches("form[data-toast-ack]")) return;
      var row = form.closest("[data-toast-run-id]");
      if (!row) return;
      var id = row.getAttribute("data-toast-run-id");
      var state = states[id] || (states[id] = {});
      dismissed[id] = true;
      if (state.timer) {
        window.clearTimeout(state.timer);
        state.timer = null;
      }
      state.phase = "acking";
      var button = form.querySelector("button[type=\"submit\"]");
      if (button) button.disabled = true;
    },
    true,
  );

  // htmx re-dispatches afterRequest on the nearest still-connected ancestor
  // when the swap detaches the trigger element: the ack response drops the row,
  // so detail.elt becomes #toast-tray rather than the form. Match the in-flight
  // request by the xhr recorded at beforeRequest, and fall back to the form
  // element for the no-swap failure events.
  function ackRequestStateId(detail) {
    var xhr = detail.xhr;
    if (xhr) {
      for (var stateId in states) {
        if (states[stateId].xhr === xhr) return stateId;
      }
    }
    var form = detail.elt;
    if (!form || !form.matches || !form.matches("form[data-toast-ack]")) return null;
    var row = form.closest("[data-toast-run-id]");
    return row ? row.getAttribute("data-toast-run-id") : null;
  }

  document.addEventListener("htmx:beforeRequest", function (event) {
    var detail = event.detail;
    var form = detail.elt;
    if (!form || !form.matches || !form.matches("form[data-toast-ack]")) return;
    var row = form.closest("[data-toast-run-id]");
    if (!row) return;
    var id = row.getAttribute("data-toast-run-id");
    var state = states[id] || (states[id] = {});
    state.xhr = detail.xhr;
  });

  // A failed Dismiss must allow a retry: drop the shared state (which had
  // suppressed auto-ack and disabled the button) and re-arm the auto-ack timer,
  // which re-enables the button. htmx reports an HTTP failure via afterRequest's
  // `failed`, but a transport failure (connection dropped, server restarting,
  // abort, timeout) fires afterRequest with no `failed` flag and then
  // sendError / sendAbort / timeout, so all four are watched.
  function recoverFromAckFailure(detail) {
    var id = ackRequestStateId(detail);
    if (id === null) return;
    delete dismissed[id];
    delete states[id];
    schedule(id, RETRY_MS);
  }

  document.addEventListener("htmx:afterRequest", function (event) {
    var detail = event.detail;
    var id = ackRequestStateId(detail);
    if (id === null) return;
    if (detail.failed || detail.successful === false) {
      recoverFromAckFailure(detail);
      return;
    }
    // Acked: the tray response drops the row, so the ack state is finished.
    // `dismissed` stays, so a row the server re-adds for the same run id is
    // hidden immediately.
    delete states[id];
  });

  ["htmx:sendError", "htmx:sendAbort", "htmx:timeout"].forEach(function (name) {
    document.addEventListener(name, function (event) {
      recoverFromAckFailure(event.detail);
    });
  });

  function observe() {
    var present = Object.create(null);
    var rows = tray.querySelectorAll("[data-toast-run-id]");
    for (var i = 0; i < rows.length; i++) {
      var row = rows[i];
      var id = row.getAttribute("data-toast-run-id");
      if (dismissed[id]) {
        removeRow(row);
        continue;
      }
      processRow(row);
      present[id] = true;
      if (!isTerminal(row)) {
        forget(id);
        continue;
      }
      if (!states[id]) schedule(id, DISPLAY_MS);
      setAckDisabled(id, states[id].phase === "acking");
    }
    Object.keys(states).forEach(function (id) {
      if (states[id].phase === "scheduled" && !present[id]) forget(id);
    });
  }

  new MutationObserver(observe).observe(tray, { childList: true });
  observe();
})();
