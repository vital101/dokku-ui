// Central in-flight busy controller (see "button async in-flight locking").
//
// Every control that starts async work — an htmx request, a persisted Dokku
// job streamed over SSE, or a JS promise — locks the clicked control and every
// other control in its logical group until that work finishes, then restores
// each control's *original* state (a control that was already disabled stays
// disabled). Locks are reference-counted, so releasing one request never
// unlocks a group another request is still holding.
//
// Group resolution, in order: data-busy-group on the trigger, on its form, on
// the closest ancestor with data-busy-group, then the trigger's form, then the
// trigger itself. Static group names (app-actions, service-actions, …) resolve
// across the whole page, which is what keeps the app toolbar, the tab forms,
// the confirm forms and the anchors in the modal locked together.
//
// htmx requests are wired through htmx's own lifecycle events, so form values
// (including the clicked named submit button) are already collected when the
// controls are disabled. Forms without hx-* attributes are locked natively on
// submit. The job lock for a `data-action-form` run is handed to actions.js,
// which releases it when the run's SSE stream reports the outcome — closing
// the modal does not unlock a job that is still running server-side.
//
// Only user-initiated htmx requests lock: htmx exposes the event that started
// a request as `triggeringEvent`, and programmatic requests (htmx.ajax panel
// refreshes) and passive triggers (hx-trigger="load", "every N", "revealed",
// "intersect") have no trusted event. Locking those would dim whole panels on
// every 5s poll, which is worse than the flash they would save.
(function () {
  "use strict";

  var CONTROLS = [
    "button",
    "input[type=\"submit\"]",
    "input[type=\"image\"]",
    "a.app-action",
    "[role=\"button\"]",
    "[data-busy-control]",
  ].join(",");

  // Controls that must stay usable while their group is locked. The run modal's
  // Close keeps working (the UX lets you close and watch the toast tray), the
  // theme toggle and copy buttons lock themselves, palette links navigate.
  // Plain navigation links never match CONTROLS, so they are never locked.
  var KEEP_ENABLED = [
    "[data-run-close]",
    "[data-theme-toggle]",
    "[data-copy]",
    "[data-palette-link]",
  ].join(",");

  var tokens = new Map(); // token id -> lock record
  var counts = new WeakMap(); // element -> active locks on it
  var prior = new WeakMap(); // element -> state saved before the first lock
  var requestTokens = new Map(); // htmx xhr -> token id
  var elementTokens = new WeakMap(); // htmx element -> token id, when xhr is absent
  var pendingJobs = []; // job tokens that produced a run fragment, awaiting actions.js
  var nativeTokens = []; // locks taken by native (non-htmx) form submits
  var seq = 0;

  function groupRoots(group) {
    if (typeof group === "string") {
      return Array.prototype.slice.call(
        document.querySelectorAll("[data-busy-group=\"" + group + "\"]"),
      );
    }
    return [group];
  }

  function groupControls(group, trigger) {
    var found = [];
    groupRoots(group).forEach(function (root) {
      if (!root || typeof root.matches !== "function") return;
      if (root.matches(CONTROLS)) found.push(root);
      var inner = root.querySelectorAll(CONTROLS);
      for (var i = 0; i < inner.length; i++) found.push(inner[i]);
    });
    // A form is a group root, not a control: adding the trigger form itself
    // would mark the whole form data-busy-disabled, which dims and disables its
    // text fields and makes the keydown guard swallow Space/Enter in them. Its
    // buttons are the controls and already prevent re-submission; other
    // non-control triggers (an hx-trigger="change" checkbox) stay locked.
    if (trigger && trigger.tagName !== "FORM" && found.indexOf(trigger) === -1) {
      found.push(trigger);
    }
    return found.filter(function (el) {
      return el === trigger || !el.matches(KEEP_ENABLED);
    });
  }

  function resolveGroup(trigger, options) {
    var explicit = options && options.group;
    if (explicit) return explicit;
    var form = trigger.form || (trigger.matches("form") ? trigger : null);
    if (trigger.hasAttribute("data-busy-group")) {
      return trigger.getAttribute("data-busy-group");
    }
    if (form && form.hasAttribute("data-busy-group")) {
      return form.getAttribute("data-busy-group");
    }
    var ancestor = trigger.closest("[data-busy-group]");
    if (ancestor) return ancestor.getAttribute("data-busy-group");
    if (form) return form;
    return trigger;
  }

  function save(el) {
    if (prior.has(el)) return;
    prior.set(el, {
      disabled: el.disabled === true,
      ariaDisabled: el.getAttribute("aria-disabled"),
      tabindex: el.getAttribute("tabindex"),
    });
  }

  function applyLock(el) {
    el.setAttribute("data-busy-disabled", "");
    if ("disabled" in el) el.disabled = true;
    // Anchors and role=button have no disabled attribute: keyboard activation
    // is blocked by the capture guard below, and aria-disabled/tabindex make
    // the state real for assistive tech and for tab order.
    if (el.tagName === "A" || el.getAttribute("role") === "button") {
      el.setAttribute("aria-disabled", "true");
      el.setAttribute("tabindex", "-1");
    }
  }

  function restore(el) {
    var saved = prior.get(el);
    el.removeAttribute("data-busy-disabled");
    if (saved) {
      if ("disabled" in el) el.disabled = saved.disabled;
      if (saved.ariaDisabled === null) el.removeAttribute("aria-disabled");
      else el.setAttribute("aria-disabled", saved.ariaDisabled);
      if (saved.tabindex === null) el.removeAttribute("tabindex");
      else el.setAttribute("tabindex", saved.tabindex);
    }
    prior.delete(el);
  }

  function markGroup(group, busy) {
    groupRoots(group).forEach(function (root) {
      if (!root || typeof root.setAttribute !== "function") return;
      if (busy) root.setAttribute("aria-busy", "true");
      else root.removeAttribute("aria-busy");
    });
  }

  // The spinner swaps the label of an `.app-action` button for a ring, so it is
  // only drawn on controls that carry that label wrapper; other htmx triggers
  // (plain buttons, lazy panels) get disabled-only, never a ring painted over
  // their visible text.
  function hasActionLabel(el) {
    return !!(el && el.querySelector && el.querySelector(":scope > .app-action-label"));
  }

  function addLock(group, trigger, options) {
    var members = groupControls(group, trigger);
    var token = {
      id: ++seq,
      group: group,
      elements: members,
      spinner: (options && options.spinner) || trigger,
      job: !!(options && options.job),
      held: false,
      claimed: false,
      hidden: null,
      released: false,
    };
    members.forEach(function (el) {
      var count = counts.get(el) || 0;
      if (count === 0) save(el);
      counts.set(el, count + 1);
      applyLock(el);
    });
    markGroup(group, true);
    if (hasActionLabel(token.spinner)) {
      token.spinner.setAttribute("data-busy", "");
    }
    tokens.set(token.id, token);
    return token;
  }

  function releaseToken(token) {
    if (!token || token.released) return;
    token.released = true;
    tokens.delete(token.id);
    token.elements.forEach(function (el) {
      var count = (counts.get(el) || 1) - 1;
      if (count > 0) counts.set(el, count);
      else {
        counts.delete(el);
        restore(el);
      }
    });
    if (token.spinner && typeof token.spinner.removeAttribute === "function") {
      token.spinner.removeAttribute("data-busy");
    }
    var stillBusy = false;
    tokens.forEach(function (other) {
      if (other.group === token.group) stillBusy = true;
    });
    if (!stillBusy) markGroup(token.group, false);
    if (token.hidden && token.hidden.parentNode) {
      token.hidden.parentNode.removeChild(token.hidden);
    }
  }

  // ---- htmx lifecycle ----------------------------------------------------

  function submitterOf(detail) {
    var config = detail.requestConfig;
    var event = config && config.triggeringEvent;
    if (!event) return null;
    if (event.submitter) return event.submitter;
    var target = event.target;
    if (target && typeof target.closest === "function") {
      return target.closest("button, input[type=\"submit\"]");
    }
    return null;
  }

  function isJob(trigger) {
    var form = trigger.form || (trigger.matches("form") ? trigger : null);
    if (!form || !form.matches("[data-action-form]")) return false;
    // Only an actual form submission starts a job: the Enter/Terminal buttons
    // sit inside the scale form on the Processes tab and are plain buttons.
    if (trigger.matches("form")) return true;
    return (
      (trigger.tagName === "BUTTON" && trigger.type === "submit") ||
      (trigger.tagName === "INPUT" && trigger.type === "submit")
    );
  }

  function peekToken(detail) {
    var id = detail.xhr ? requestTokens.get(detail.xhr) : undefined;
    if (id === undefined) id = elementTokens.get(detail.elt);
    return id === undefined ? null : id;
  }

  function claimRequest(detail) {
    var id = detail.xhr ? requestTokens.get(detail.xhr) : undefined;
    if (id === undefined) id = elementTokens.get(detail.elt);
    if (id === undefined) return null;
    if (detail.xhr) requestTokens.delete(detail.xhr);
    elementTokens.delete(detail.elt);
    return id;
  }

  // Only user-initiated requests lock. htmx reports the event that started a
  // request as `triggeringEvent`, and it is a trusted event only for a real
  // click, keypress, change, native form submit, etc. Programmatic requests
  // (`htmx.ajax` panel refreshes, htmx.trigger) and passive triggers
  // (`hx-trigger="load"`, `every N`, `revealed`, `intersect`) have no trusted
  // triggering event, so locking them would dim whole panels for seconds and
  // disable their controls on every poll.
  function userTriggered(detail) {
    var event = detail.requestConfig && detail.requestConfig.triggeringEvent;
    return !!event && event.isTrusted === true;
  }

  document.body.addEventListener("htmx:beforeRequest", function (event) {
    var detail = event.detail;
    if (!userTriggered(detail)) return;
    var token = addLock(resolveGroup(detail.elt), detail.elt, {
      job: isJob(detail.elt),
      spinner: submitterOf(detail),
    });
    if (detail.xhr) requestTokens.set(detail.xhr, token.id);
    elementTokens.set(detail.elt, token.id);
  });

  // htmx fires afterSwap before afterRequest, so the run hand-off has to happen
  // on the swap: busy.js publishes the job token here, actions.js claims it in
  // its own afterSwap listener (busy.js loads first, so it runs first), and the
  // lock then lives with the SSE stream rather than with the request.
  document.body.addEventListener("htmx:afterSwap", function (event) {
    var detail = event.detail;
    var id = peekToken(detail);
    if (id === null) return;
    var token = tokens.get(id);
    if (!token || !token.job) return;
    var target = detail.target;
    // Same target condition as actions.js's afterSwap handler: only a run
    // fragment swapped into the modal is claimed there. Pushing anything else
    // would leave a stale id in pendingJobs.
    if (target && target.id === "modal-content" && target.querySelector("[data-run]")) {
      token.held = true;
      pendingJobs.push(id);
    }
  });

  document.body.addEventListener("htmx:afterRequest", function (event) {
    var id = claimRequest(event.detail);
    if (id === null) return;
    var token = tokens.get(id);
    // A run fragment hands the lock to actions.js; the SSE `done` handler
    // releases it. Everything else (confirm card, validation, error) unlocks
    // when its own request finishes.
    if (token && token.job && token.claimed) return;
    releaseToken(token);
  });

  // Only the request that failed unlocks; an unrelated htmx failure must never
  // clear a running job's lock. afterRequest fires for these too, so the token
  // is normally already gone and these are just belt-and-braces.
  ["htmx:sendError", "htmx:responseError", "htmx:sendAbort", "htmx:timeout"].forEach(
    function (name) {
      document.body.addEventListener(name, function (event) {
        var id = claimRequest(event.detail);
        if (id !== null) releaseToken(tokens.get(id));
      });
    },
  );

  // ---- native full-page forms -------------------------------------------

  function hasHx(el) {
    for (var i = 0; i < el.attributes.length; i++) {
      var name = el.attributes[i].name;
      if (name.indexOf("hx-") === 0 || name.indexOf("data-hx-") === 0) return true;
    }
    return false;
  }

  document.addEventListener(
    "submit",
    function (event) {
      var form = event.target;
      if (!form || typeof form.matches !== "function") return;
      if (window.htmx && hasHx(form)) return; // htmx owns this form
      var submitter = event.submitter;
      var token = addLock(resolveGroup(form), form, { spinner: submitter });
      // Disabling the submitter before the browser serializes the form would
      // drop its name/value, so mirror it into a hidden field.
      if (submitter && submitter.name) {
        var hidden = document.createElement("input");
        hidden.type = "hidden";
        hidden.name = submitter.name;
        hidden.value = submitter.value;
        form.appendChild(hidden);
        token.hidden = hidden;
      }
      nativeTokens.push(token.id);
    },
    true,
  );

  // A bfcache restore brings the page back with the locks of the submit that
  // navigated away; navigation in the normal case replaces the document.
  window.addEventListener("pageshow", function (event) {
    if (!event.persisted) return;
    nativeTokens.forEach(function (id) {
      releaseToken(tokens.get(id));
    });
    nativeTokens = [];
  });

  // ---- keyboard / programmatic activation guard ------------------------

  function blockActivation(event) {
    var el =
      event.target && event.target.closest
        ? event.target.closest("[data-busy-disabled]")
        : null;
    if (!el) return;
    event.preventDefault();
    event.stopPropagation();
    if (typeof event.stopImmediatePropagation === "function") {
      event.stopImmediatePropagation();
    }
  }

  document.addEventListener("click", blockActivation, true);
  document.addEventListener("keydown", function (event) {
    if (event.key !== "Enter" && event.key !== " ") return;
    var el =
      event.target && event.target.closest
        ? event.target.closest("[data-busy-disabled]")
        : null;
    // Only a locked control is keyboard-guarded: a text field that happens to
    // sit inside a locked container must keep accepting spaces and enter.
    if (!el || !el.matches(CONTROLS)) return;
    blockActivation(event);
  }, true);

  window.DokkuBusy = {
    lock: function (trigger, options) {
      return addLock(resolveGroup(trigger, options), trigger, options).id;
    },
    // Locks a whole group on behalf of JS-owned async work (live log streams).
    lockGroup: function (group, options) {
      var members = groupControls(group, null);
      return addLock(group, members[0] || null, options).id;
    },
    release: function (id) {
      var token = tokens.get(id);
      if (token) releaseToken(token);
    },
    isLocked: function (el) {
      return (counts.get(el) || 0) > 0;
    },
    // Lock the trigger and release when the promise settles (copy buttons).
    lockAndReleaseOn: function (trigger, options, promise) {
      var id = addLock(resolveGroup(trigger, options), trigger, options).id;
      promise.then(
        function () {
          releaseToken(tokens.get(id));
        },
        function () {
          releaseToken(tokens.get(id));
        },
      );
      return id;
    },
    // actions.js takes the lock of the job request whose run fragment just
    // landed, so the lock outlives the modal and dies with the SSE stream.
    claimJobToken: function () {
      // Skip ids of tokens that were already released (a run fragment that
      // never produced a stream), so a stale entry cannot steal the hand-off
      // from the next job and unlock it when its request finishes.
      var id = pendingJobs.shift();
      while (id !== undefined && !tokens.has(id)) id = pendingJobs.shift();
      var token = tokens.get(id);
      if (token) token.claimed = true;
      return id;
    },
  };
})();
