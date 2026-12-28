// Progressive enhancement for the app terminal modal (Processes tab):
// creates an xterm.js emulator over the ticket-gated WebSocket at
// `/apps/{name}/terminal/ws`. The server mints a single-use ticket from the
// CSRF-protected POST and bridges raw bytes to an SSH PTY running
// `dokku enter`. Closing the modal closes the WebSocket and ends the session.
(function () {
  "use strict";

  var active = null;

  function terminalTheme() {
    var light = document.documentElement.getAttribute("data-theme") === "light";
    if (light) {
      return {
        background: "#f1f5f9",
        foreground: "#0f172a",
        cursor: "#047857",
        cursorAccent: "#f1f5f9",
        selectionBackground: "#cbd5e1",
      };
    }
    return {
      background: "#020617",
      foreground: "#e2e8f0",
      cursor: "#34d399",
      cursorAccent: "#020617",
      selectionBackground: "#334155",
    };
  }

  function setStatus(el, text, kind) {
    if (!el) return;
    el.textContent = text;
    el.classList.remove("text-emerald-400", "text-red-400", "text-slate-400");
    if (kind === "ok") el.classList.add("text-emerald-400");
    else if (kind === "error") el.classList.add("text-red-400");
    else el.classList.add("text-slate-400");
  }

  function stopActive() {
    if (!active) return;
    var session = active;
    active = null;
    session.dispose();
  }

  function start(panel) {
    stopActive();
    if (!panel || !panel.isConnected) return;
    var mount = panel.querySelector("[data-terminal-mount]");
    var status = panel.querySelector("[data-terminal-status]");
    var disconnect = panel.querySelector("[data-terminal-disconnect]");
    if (!mount || !window.Terminal || !window.FitAddon) {
      setStatus(status, "Terminal unavailable", "error");
      return;
    }

    var term = new window.Terminal({
      cursorBlink: true,
      fontFamily:
        'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, "Liberation Mono", "Courier New", monospace',
      fontSize: 13,
      scrollback: 1000,
      theme: terminalTheme(),
    });
    var fit = new window.FitAddon.FitAddon();
    term.loadAddon(fit);
    term.open(mount);

    var ws = null;
    var disposed = false;
    var ended = false;
    var failed = false;
    var raf = 0;

    function sendResize() {
      if (!ws || ws.readyState !== WebSocket.OPEN) return;
      ws.send(JSON.stringify({ type: "resize", cols: term.cols, rows: term.rows }));
    }

    function fitNow() {
      if (disposed) return;
      try {
        fit.fit();
      } catch (err) {
        // The overlay may still be hidden on the first animation frame.
        return;
      }
      sendResize();
    }

    function scheduleFit() {
      if (disposed || raf) return;
      raf = window.requestAnimationFrame(function () {
        raf = 0;
        fitNow();
      });
    }

    function markDisconnected(ok) {
      ended = true;
      setStatus(status, ok ? "Disconnected" : "Connection lost", ok ? "idle" : "error");
      if (disconnect) disconnect.disabled = true;
    }

    function writeNotice(message) {
      if (!message) return;
      // Server-generated control message; xterm parses it as terminal text
      // (never HTML).
      term.writeln("\r\n\x1b[2m" + message + "\x1b[0m");
    }

    term.onData(function (data) {
      if (ws && ws.readyState === WebSocket.OPEN) {
        ws.send(new TextEncoder().encode(data));
      }
    });
    term.onResize(function () {
      sendResize();
    });

    var resizeObserver = null;
    if (window.ResizeObserver) {
      resizeObserver = new ResizeObserver(scheduleFit);
      resizeObserver.observe(mount);
    }
    function onWindowResize() {
      scheduleFit();
    }
    window.addEventListener("resize", onWindowResize);

    var themeObserver = null;
    if (window.MutationObserver) {
      themeObserver = new MutationObserver(function () {
        if (!disposed) term.options.theme = terminalTheme();
      });
      themeObserver.observe(document.documentElement, {
        attributes: true,
        attributeFilter: ["data-theme"],
      });
    }

    function dispose() {
      if (disposed) return;
      disposed = true;
      if (raf) window.cancelAnimationFrame(raf);
      if (resizeObserver) resizeObserver.disconnect();
      if (themeObserver) themeObserver.disconnect();
      window.removeEventListener("resize", onWindowResize);
      if (ws) {
        try {
          ws.close(1000, "closed");
        } catch (err) {
          // already closed
        }
        ws = null;
      }
      term.dispose();
    }

    active = {
      dispose: dispose,
      panel: panel,
    };

    if (disconnect) {
      disconnect.addEventListener("click", function () {
        markDisconnected(true);
        if (ws) {
          try {
            ws.close(1000, "disconnected");
          } catch (err) {
            // already closed
          }
          ws = null;
        }
      });
    }

    var body = new URLSearchParams();
    body.set("csrf_token", panel.getAttribute("data-csrf-token") || "");
    body.set("target_kind", panel.getAttribute("data-target-kind") || "");
    body.set("target", panel.getAttribute("data-target") || "");
    var app = encodeURIComponent(panel.getAttribute("data-app") || "");

    fetch(panel.getAttribute("data-ticket-url") || "", {
      method: "POST",
      credentials: "same-origin",
      headers: {
        "Content-Type": "application/x-www-form-urlencoded",
        Accept: "application/json",
      },
      body: body.toString(),
    })
      .then(function (response) {
        return response.text().then(function (text) {
          var data = null;
          try {
            data = JSON.parse(text);
          } catch (err) {
            data = null;
          }
          if (!response.ok || !data || !data.ticket) {
            throw new Error(
              (data && data.error) || "Could not open a terminal session."
            );
          }
          return data.ticket;
        });
      })
      .then(function (ticket) {
        if (disposed || ended) return;
        fitNow();
        var scheme = window.location.protocol === "https:" ? "wss:" : "ws:";
        var url =
          scheme +
          "//" +
          window.location.host +
          "/apps/" +
          app +
          "/terminal/ws?ticket=" +
          encodeURIComponent(ticket) +
          "&cols=" +
          term.cols +
          "&rows=" +
          term.rows;
        var socket = new WebSocket(url);
        ws = socket;
        socket.binaryType = "arraybuffer";

        socket.onopen = function () {
          if (disposed || ended) {
            socket.close();
            return;
          }
          setStatus(status, "Connected", "ok");
          term.focus();
          sendResize();
        };
        socket.onmessage = function (event) {
          if (disposed) return;
          if (typeof event.data === "string") {
            var control = null;
            try {
              control = JSON.parse(event.data);
            } catch (err) {
              return;
            }
            if (control && control.type === "ended") {
              markDisconnected(!!control.ok);
              writeNotice(control.message || "Terminal session ended.");
            }
            return;
          }
          if (ended) return;
          term.write(new Uint8Array(event.data));
        };
        socket.onerror = function () {
          if (disposed || ended) return;
          failed = true;
          setStatus(status, "Connection failed", "error");
        };
        socket.onclose = function () {
          if (ws === socket) ws = null;
          if (disposed) return;
          if (!ended) {
            if (failed) {
              ended = true;
              setStatus(status, "Connection failed", "error");
              if (disconnect) disconnect.disabled = true;
            } else {
              markDisconnected(true);
              writeNotice("Terminal session closed.");
            }
          }
        };
      })
      .catch(function (err) {
        if (disposed || ended) return;
        setStatus(status, "Unavailable", "error");
        writeNotice((err && err.message) || "Could not open a terminal session.");
      });

    // Focus after the modal overlay becomes visible so width/height are real.
    window.requestAnimationFrame(function () {
      fitNow();
      term.focus();
    });
  }

  document.body.addEventListener("htmx:afterSwap", function (event) {
    var target = event.detail.target;
    if (!target) return;
    if (target.id === "modal-content") {
      stopActive();
      var panel = target.querySelector("[data-terminal-panel]");
      if (panel) {
        // Let actions.js set data-open / data-terminal-open first, then fit
        // against the visible layout.
        window.requestAnimationFrame(function () {
          if (panel.isConnected) start(panel);
        });
      }
    }
  });

  window.addEventListener("modal:closed", stopActive);
  window.addEventListener("pagehide", stopActive);
})();
