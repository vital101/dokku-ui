// Progressive enhancement for the live log panel (templates/apps/logs.html):
// a source selector (app / nginx access / nginx error), a Pause/Resume toggle
// and Clear, backed by the generic SSE stream at
// `/apps/{name}/logs/stream?source=…&tail=1`. Without JS the panel stays
// hidden and the bounded htmx log viewer is all that renders.
//
// Opening a stream is async work, so the clicked control and its group
// (`log-source` / `log-toggle`, see templates) stay disabled until the
// connection opens or fails terminally — a double click cannot stack streams.
// If the endpoint never opens (server down), a fallback timer unlocks the
// group so the panel stays usable while EventSource keeps reconnecting.
// Clear lives in its own group (`log-clear`) and stays usable while a stream
// is opening.
(function () {
  "use strict";

  var panel = document.getElementById("live-log-panel");
  if (!panel) return;

  var busy = window.DokkuBusy;
  var app = panel.getAttribute("data-app");
  // Service panels set an explicit stream URL; app panels build source-aware
  // URLs from the data-app attribute.
  var streamBase = panel.getAttribute("data-stream-base");
  var log = panel.querySelector("[data-live-log]");
  var toggle = panel.querySelector("[data-log-toggle]");
  var processInput = panel.querySelector("[data-log-process]");
  var source = null;
  var currentSource = "logs";
  // The control whose group is held while a stream is opening, plus its token.
  var openingTrigger = null;
  var openingToken = null;
  // A stream whose endpoint is unreachable never reaches `open` (EventSource
  // reconnects in `CONNECTING` forever), so the opening lock falls back on a
  // timer: the controls unlock and the user can retry, while the connection
  // keeps trying in the background.
  var OPEN_FALLBACK_MS = 10000;
  var openingTimer = null;

  function processFilter() {
    return processInput ? processInput.value.trim() : "";
  }

  function streamUrl() {
    if (streamBase) {
      return streamBase + "?tail=1";
    }
    var url =
      "/apps/" + app + "/logs/stream?source=" + currentSource + "&tail=1";
    var process = processFilter();
    // The process filter only applies to the app's own log source.
    if (process && currentSource === "logs") {
      url += "&process=" + encodeURIComponent(process);
    }
    return url;
  }

  function releaseOpening() {
    if (openingTimer !== null) {
      window.clearTimeout(openingTimer);
      openingTimer = null;
    }
    if (openingToken !== null && busy) busy.release(openingToken);
    openingToken = null;
  }

  function openStream(trigger) {
    stopStream();
    openingTrigger = trigger || openingTrigger;
    if (busy && openingTrigger) openingToken = busy.lock(openingTrigger);
    openingTimer = window.setTimeout(releaseOpening, OPEN_FALLBACK_MS);

    source = new EventSource(streamUrl());
    source.addEventListener("open", releaseOpening);
    source.addEventListener("line", function (event) {
      log.textContent += event.data + "\n";
      log.scrollTop = log.scrollHeight;
    });
    // The server caps a live tail's lifetime and sends this before closing;
    // reopen immediately so the panel keeps tailing without a visible gap.
    source.addEventListener("end", function () {
      stopStream();
      openStream(openingTrigger);
    });
    source.addEventListener("error", function (event) {
      // Only a server-sent error (which carries data) is terminal. Transport
      // errors may be a transient disconnect, so leave those to the
      // EventSource automatic reconnect instead of stopping the panel.
      if (!event.data) return;
      stopStream();
      log.textContent += "Error: " + event.data + "\n";
      log.scrollTop = log.scrollHeight;
    });
    source.onerror = function () {
      if (!source || source.readyState !== EventSource.CLOSED) return;
      stopStream();
      log.textContent += "Live stream ended.\n";
      log.scrollTop = log.scrollHeight;
    };
  }

  function stopStream() {
    if (source) {
      source.close();
      source = null;
    }
    // Releasing the opening lock is idempotent, so the pause, clear, pagehide
    // and terminal-error paths all share it.
    releaseOpening();
  }

  panel.querySelectorAll("[data-source]").forEach(function (button) {
    button.addEventListener("click", function () {
      currentSource = button.getAttribute("data-source");
      log.textContent = "";
      openStream(button);
    });
  });

  toggle.addEventListener("click", function () {
    if (source) {
      stopStream();
      toggle.textContent = "Resume";
      toggle.classList.remove("bg-emerald-700", "hover:bg-emerald-800");
      toggle.classList.add("bg-slate-800");
    } else {
      openStream(toggle);
      toggle.textContent = "Pause";
      toggle.classList.add("bg-emerald-700", "hover:bg-emerald-800");
      toggle.classList.remove("bg-slate-800");
    }
  });

  panel.querySelector("[data-log-clear]").addEventListener("click", function () {
    log.textContent = "";
  });

  if (processInput) {
    processInput.addEventListener("change", function () {
      if (!source) return;
      log.textContent = "";
      // No clicked button on this path, so the toggle group holds the lock.
      openStream(toggle);
    });
  }

  // Closing the tab or navigating away must release the server-side tail.
  window.addEventListener("pagehide", stopStream);
  window.addEventListener("beforeunload", stopStream);

  panel.classList.remove("hidden");
  openStream();
})();
