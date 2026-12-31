// Progressive enhancement for app actions (see templates/apps/show.html and
// templates/apps/partials/processes.html):
//
//  * an action POST swaps a "run" fragment into the modal, which then streams
//    the dokku command's output over Server-Sent Events;
//  * the clicked control and every control in its busy group stay disabled
//    while the work is in flight (see static/js/busy.js), and the run's job
//    lock is held until the stream reports the outcome;
//  * when the run finishes, a green/red banner states the outcome, the page's
//    data fragment refreshes, and buttons come back.
//
// Without this script the forms fall back to plain POST + redirect.
(function () {
  "use strict";

  var busy = window.DokkuBusy;

  // run url -> { runEl, token, source, finished } — one record per in-flight
  // job, so closing a modal, opening a second run, or an unrelated htmx
  // request can never cut short a stream or unlock a running job.
  var runs = {};

  function overlay() {
    return document.querySelector("[data-modal-overlay]");
  }

  function modalContent() {
    return document.getElementById("modal-content");
  }

  function openModal() {
    var o = overlay();
    if (o) o.setAttribute("data-open", "");
  }

  function closeModal() {
    var o = overlay();
    if (o) {
      o.removeAttribute("data-open");
      o.removeAttribute("data-run-open");
      o.removeAttribute("data-terminal-open");
    }
    var c = modalContent();
    if (c) c.innerHTML = "";
    // Deliberately does NOT stop the stream and does NOT release the job lock:
    // the job keeps running server-side, the toast tray tracks its outcome,
    // and the group stays locked until the stream reports done.
    window.dispatchEvent(new CustomEvent("modal:closed"));
  }

  function releaseRun(record) {
    if (record.token !== null && record.token !== undefined && busy) {
      busy.release(record.token);
    }
    record.token = null;
  }

  function showOutcome(record, ok, message) {
    var outcome = record.runEl.querySelector("[data-run-outcome]");
    if (outcome) {
      outcome.setAttribute("data-state", ok ? "ok" : "error");
      outcome.textContent = message;
      outcome.classList.remove("hidden");
    }
    var spinner = record.runEl.querySelector("[data-run-spinner]");
    if (spinner) spinner.classList.add("hidden");
  }

  function refreshPanel(record) {
    var refresh = record.runEl.getAttribute("data-refresh");
    if (refresh && window.htmx) {
      window.htmx.ajax("GET", refresh, { target: "#app-panel", swap: "innerHTML" });
    }
  }

  function startRun(run) {
    var url = run.getAttribute("data-run-url");
    if (!url || runs[url]) return;

    var record = {
      runEl: run,
      token: busy ? busy.claimJobToken() : null,
      source: new EventSource(url),
      finished: false,
    };
    runs[url] = record;

    record.source.addEventListener("line", function (event) {
      // A detached run keeps streaming for the lock; its log is dropped, the
      // toast tray carries the outcome to the user instead.
      if (!document.contains(run)) return;
      var log = run.querySelector("[data-run-log]");
      if (!log) return;
      log.textContent += event.data + "\n";
      log.scrollTop = log.scrollHeight;
    });

    record.source.addEventListener("done", function (event) {
      record.finished = true;
      record.source.close();
      record.source = null;
      var payload;
      try {
        payload = JSON.parse(event.data);
      } catch (err) {
        payload = { ok: false, message: "Unexpected server response." };
      }
      releaseRun(record);
      // Drop the record once the stream is finished: it holds the run element
      // (and its log text), which must not stay reachable after the modal is
      // cleared or replaced by the next run.
      delete runs[url];
      if (document.contains(run)) showOutcome(record, !!payload.ok, payload.message || "");
      if (payload.redirect) {
        // Destroy and friends still leave the page even with the modal closed.
        window.location.href = payload.redirect;
        return;
      }
      refreshPanel(record);
    });

    record.source.onerror = function () {
      // A reconnecting EventSource stays CONNECTING; only a killed stream
      // (expired run, server error) is CLOSED — that is the terminal failure.
      if (record.finished || !record.source || record.source.readyState !== EventSource.CLOSED) {
        return;
      }
      record.finished = true;
      record.source = null;
      releaseRun(record);
      delete runs[url];
      if (document.contains(run)) showOutcome(record, false, "Lost connection to the action stream.");
    };
  }

  document.body.addEventListener("htmx:afterSwap", function (event) {
    var target = event.detail.target;
    if (!target || target.id !== "modal-content") return;
    var o = overlay();
    var run = target.querySelector("[data-run]");
    var terminal = target.querySelector("[data-terminal-panel]");
    if (o) {
      if (run) o.setAttribute("data-run-open", "");
      else o.removeAttribute("data-run-open");
      if (terminal) o.setAttribute("data-terminal-open", "");
      else o.removeAttribute("data-terminal-open");
    }
    openModal();
    if (run) {
      startRun(run);
    }
    // Validation errors and confirm dialogs have no run: busy.js releases the
    // request's own lock in htmx:afterRequest, so nothing stays locked.
  });

  document.addEventListener("click", function (event) {
    if (event.target.closest("[data-run-close]") || event.target.closest("[data-modal-close]")) {
      closeModal();
      return;
    }
    if (event.target.matches("[data-modal-overlay]")) {
      closeModal();
    }
  });

  document.addEventListener("keydown", function (event) {
    var o = overlay();
    // Escape belongs to the terminal (vim, less, readline cancel), not to
    // the modal close shortcut, while focus is inside xterm.
    if (event.target && event.target.closest && event.target.closest(".xterm")) return;
    if (event.key === "Escape" && o && o.hasAttribute("data-open")) {
      closeModal();
    }
  });

  // "Deploy from *" source dropdowns: when a known-good source is selected,
  // hide + disable the free-text input (disabled fields are not submitted, and
  // the server prefers the select anyway); "Other…" reveals it. Server-side
  // the select always wins, so this is purely cosmetic — without JS both
  // controls stay visible and functional.
  function syncSourceSelect(select) {
    var input = document.getElementById(select.getAttribute("data-source-input"));
    if (!input) return;
    var wrap = input.closest("[data-source-input-wrap]") || input;
    var isOther = select.value === "other" || !select.value;
    wrap.classList.toggle("hidden", !isOther);
    input.disabled = !isOther;
  }

  function initSourceSelects(root) {
    (root || document).querySelectorAll("[data-source-select]").forEach(syncSourceSelect);
  }

  document.addEventListener("change", function (event) {
    var select = event.target.closest("[data-source-select]");
    if (select) syncSourceSelect(select);
  });

  document.addEventListener("htmx:afterSwap", function (event) {
    initSourceSelects(event.detail.target);
  });

  document.addEventListener("DOMContentLoaded", function () {
    initSourceSelects(document);
  });

  // Copy-to-clipboard for readonly fields (push URL, deploy key). The field is
  // named by id in data-copy; the button locks itself while the clipboard
  // promise is pending and briefly confirms. Rejections are handled so a
  // blocked clipboard never leaves the button locked.
  var copyTimers = new WeakMap();

  document.addEventListener("click", function (event) {
    var button = event.target.closest("[data-copy]");
    if (!button) return;
    var field = document.getElementById(button.getAttribute("data-copy"));
    if (!field || !navigator.clipboard) return;
    var value = field.value !== undefined ? field.value : field.textContent;
    // The copy button locks only itself: a copy click must not disable the
    // surrounding app/service toolbar it happens to sit inside.
    var token = busy ? busy.lock(button, { group: button }) : null;
    function release() {
      if (token !== null && busy) busy.release(token);
    }
    navigator.clipboard.writeText(value).then(
      function () {
        release();
        var label = button.getAttribute("data-copy-label") || "Copy";
        button.textContent = "Copied";
        if (copyTimers.has(button)) window.clearTimeout(copyTimers.get(button));
        copyTimers.set(
          button,
          window.setTimeout(function () {
            button.textContent = label;
            copyTimers.delete(button);
          }, 1500),
        );
      },
      function () {
        release();
      },
    );
  });
})();
