// Auto-dismiss completed toast tray rows after 3 seconds (see
// templates/partials/toasts.html). Timers are keyed by run id so the tray's
// 5-second htmx refresh does not restart them. Dismissal still goes through
// the CSRF-protected ack endpoint, so it is durable across reloads and tabs.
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
      present[id] = true;
      if (!isTerminal(row)) {
        forget(id);
        continue;
      }
      if (!states[id]) schedule(id, DISPLAY_MS);
    }
    Object.keys(states).forEach(function (id) {
      if (states[id].phase === "scheduled" && !present[id]) forget(id);
    });
  }

  new MutationObserver(observe).observe(tray, { childList: true });
  observe();
})();
