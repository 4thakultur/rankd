// SPDX-License-Identifier: AGPL-3.0-only
// Rankd — minimal progressive enhancement. Everything works without JS; this adds
// drag-to-rate, bottom sheets, edge swipe navigation and poster fade-in.
(function () {
  "use strict";
  document.documentElement.classList.add("js");

  // ---------------------------------------------------------------- posters
  function markLoaded(img) {
    if (img.classList && img.classList.contains("poster-img")) img.classList.add("loaded");
  }
  document.addEventListener("load", function (e) { markLoaded(e.target); }, true);
  document.addEventListener("error", function (e) { markLoaded(e.target); }, true);
  function markComplete(root) {
    (root || document).querySelectorAll("img.poster-img").forEach(function (img) {
      if (img.complete) markLoaded(img);
    });
  }

  // ---------------------------------------------------------------- star rating (tap + drag)
  var drag = null;
  function valueAt(widget, clientX) {
    var r = widget.getBoundingClientRect();
    var ratio = (clientX - r.left) / r.width;
    return Math.max(1, Math.min(10, Math.ceil(ratio * 10)));
  }
  function setValue(widget, v) {
    widget.dataset.value = String(v);
    var range = widget.querySelector(".stars-range");
    if (range) range.value = String(v);
  }
  document.addEventListener("pointerdown", function (e) {
    var widget = e.target.closest && e.target.closest(".stars-input");
    if (!widget) return;
    e.preventDefault();
    drag = { widget: widget, start: widget.dataset.value };
    widget.classList.add("dragging");
    widget.setPointerCapture && widget.setPointerCapture(e.pointerId);
    setValue(widget, valueAt(widget, e.clientX));
  });
  document.addEventListener("pointermove", function (e) {
    if (!drag) return;
    setValue(drag.widget, valueAt(drag.widget, e.clientX));
  });
  function endDrag() {
    if (!drag) return;
    var w = drag.widget;
    w.classList.remove("dragging");
    // No haptics on the web: a small spring animation confirms the rating.
    w.classList.remove("pop"); void w.offsetWidth; w.classList.add("pop");
    var range = w.querySelector(".stars-range");
    if (range && w.dataset.value !== drag.start) {
      range.dispatchEvent(new Event("change", { bubbles: true }));
    }
    drag = null;
  }
  document.addEventListener("pointerup", endDrag);
  document.addEventListener("pointercancel", endDrag);
  // Keyboard: the hidden range input keeps the widget accessible (arrow keys).
  document.addEventListener("input", function (e) {
    if (e.target.classList && e.target.classList.contains("stars-range")) {
      e.target.closest(".stars-input").dataset.value = e.target.value;
    }
  });

  // ---------------------------------------------------------------- bottom sheet
  var sheet = function () { return document.getElementById("sheet"); };
  function closeSheet() {
    var s = sheet();
    if (s && s.open) {
      s.close();
      var body = document.getElementById("sheet-body");
      if (body) body.innerHTML = "";
    }
  }
  document.addEventListener("click", function (e) {
    var s = sheet();
    if (!s || !s.open) return;
    if (e.target === s) { closeSheet(); return; } // tap on the backdrop
    var closer = e.target.closest && e.target.closest("[data-close-sheet]");
    if (closer && s.contains(closer)) { e.preventDefault(); closeSheet(); }
  });
  // Swipe down on the grabber to dismiss.
  var swipe = null;
  document.addEventListener("touchstart", function (e) {
    if (e.target.classList && e.target.classList.contains("sheet-grabber")) swipe = e.touches[0].clientY;
  }, { passive: true });
  document.addEventListener("touchend", function (e) {
    if (swipe !== null && e.changedTouches[0].clientY - swipe > 60) closeSheet();
    swipe = null;
  });

  // ---------------------------------------------------------------- edge swipe navigation
  // iOS-style interactive pop: swipe right from the left edge and the current page
  // follows the finger, uncovering the previous page underneath (parallax + dimming);
  // swipe left from the right edge and the next page slides in over the current one.
  //
  // htmx keeps no history cache here (historyCacheSize = 0), so the previous page is not
  // in the DOM. We keep our own lightweight snapshot (the #main HTML + scroll position)
  // of each page as we leave it, in sessionStorage, and render it under the gesture.
  // Every history entry gets an id in history.state so we know which snapshot is the
  // previous / next one.
  var SNAP_MAX = 12;
  function store(key, val) {
    try {
      if (val === null) sessionStorage.removeItem(key); else sessionStorage.setItem(key, JSON.stringify(val));
    } catch (_) { /* quota or private mode: the gesture falls back to a blank underlay */ }
  }
  function load(key) {
    try { return JSON.parse(sessionStorage.getItem(key) || "null"); } catch (_) { return null; }
  }
  function newId() { return Date.now().toString(36) + Math.random().toString(36).slice(2, 7); }
  function entry() { var s = window.history.state; return s && s.rankd; }

  // htmx calls replaceState({htmx: true}) on the entry it leaves or restores, which would
  // wipe our id. Carry it over, and give every pushed entry a fresh id linked to its parent.
  var nativePush = window.history.pushState.bind(window.history);
  var nativeReplace = window.history.replaceState.bind(window.history);
  window.history.replaceState = function (state, title, url) {
    var cur = entry();
    if (cur && state && typeof state === "object" && !state.rankd) state = Object.assign({}, state, { rankd: cur });
    return nativeReplace(state, title, url);
  };
  window.history.pushState = function (state, title, url) {
    var from = shownId;
    var id = newId();
    if (from) { var links = load("rankd-next") || {}; links[from] = id; store("rankd-next", links); }
    state = Object.assign({}, (state && typeof state === "object") ? state : {}, { rankd: { id: id, prev: from } });
    var r = nativePush(state, title, url);
    shownId = id;
    return r;
  };
  // A full page load (first visit, non-boosted navigation) has no id yet.
  var shownId;
  var wasKnownEntry = !!entry();
  (function () {
    var cur = entry();
    if (!cur) {
      var prev = load("rankd-last-shown");
      cur = { id: newId(), prev: prev };
      nativeReplace(Object.assign({}, window.history.state || {}, { rankd: cur }), "", window.location.href);
      if (prev) { var links = load("rankd-next") || {}; links[prev] = cur.id; store("rankd-next", links); }
    }
    shownId = cur.id;
  })();

  // Serialize the page as it looks right now: typed input values and checkboxes are
  // properties, not attributes, so copy them over or innerHTML would lose them.
  function serializeMain(main) {
    var clone = main.cloneNode(true);
    var src = main.querySelectorAll("input, textarea, select");
    var dst = clone.querySelectorAll("input, textarea, select");
    for (var i = 0; i < src.length && i < dst.length; i++) {
      var a = src[i], b = dst[i];
      if (a.type === "checkbox" || a.type === "radio") {
        if (a.checked) b.setAttribute("checked", ""); else b.removeAttribute("checked");
      } else if (a.tagName === "TEXTAREA") {
        b.textContent = a.value;
      } else if (a.tagName === "SELECT") {
        for (var j = 0; j < a.options.length; j++) {
          if (a.options[j].selected) b.options[j].setAttribute("selected", ""); else b.options[j].removeAttribute("selected");
        }
      } else if (a.type !== "password" && a.type !== "file" && a.type !== "hidden") {
        b.setAttribute("value", a.value);
      }
    }
    clone.querySelectorAll(".htmx-request, .htmx-settling, .htmx-swapping, .htmx-added").forEach(function (el) {
      el.classList.remove("htmx-request", "htmx-settling", "htmx-swapping", "htmx-added");
    });
    return clone.innerHTML;
  }
  function saveSnapshot() {
    var main = document.getElementById("main");
    if (!main || !shownId) return;
    var nav = document.querySelector(".tabbar");
    store("rankd-snap:" + shownId, {
      html: serializeMain(main),
      y: window.scrollY,
      title: document.title,
      tabs: nav ? nav.innerHTML : null,
      t: Date.now()
    });
    var order = (load("rankd-snaps") || []).filter(function (id) { return id !== shownId; });
    order.push(shownId);
    while (order.length > SNAP_MAX) store("rankd-snap:" + order.shift(), null);
    store("rankd-snaps", order);
  }
  // Fired by htmx right before leaving a page (boosted link, pushed search).
  document.addEventListener("htmx:beforeHistorySave", saveSnapshot);
  window.addEventListener("pagehide", function () {
    saveSnapshot();
    store("rankd-last-shown", shownId);
  });

  // Like a UINavigationController: the page you go back to is the one you left, at the
  // same scroll position, shown instantly (no network round trip). Only pages you
  // navigate *to* start at the top. If something was changed since we left that page
  // (rated, logged, added to a watchlist…), its content is refreshed quietly in place.
  if ("scrollRestoration" in window.history) window.history.scrollRestoration = "manual";
  function markDirty() { store("rankd-mut", Date.now()); }
  document.addEventListener("htmx:afterRequest", function (e) {
    var verb = e.detail.requestConfig && e.detail.requestConfig.verb;
    if (e.detail.successful && verb && verb !== "get") markDirty();
  });
  document.addEventListener("submit", function (e) {
    var f = e.target;
    if (f && f.method && f.method.toLowerCase() === "post") markDirty();
  }, true);

  function refreshInPlace(id) {
    var url = window.location.href;
    fetch(url, { credentials: "same-origin", headers: { Accept: "text/html" } }).then(function (r) {
      if (!r.ok || r.redirected) return null;
      return r.text();
    }).then(function (text) {
      if (!text || shownId !== id || window.location.href !== url) return;
      var doc = new DOMParser().parseFromString(text, "text/html");
      var fresh = doc.getElementById("main");
      var main = document.getElementById("main");
      if (!fresh || !main) return;
      var y = window.scrollY;
      main.innerHTML = fresh.innerHTML;
      window.scrollTo(0, y);
      if (window.htmx) window.htmx.process(main);
      markComplete(main);
    }).catch(function () { /* offline: keep the snapshot */ });
  }

  function restoreSnapshot(id, snap) {
    var main = document.getElementById("main");
    if (!main) return false;
    closeSheet();
    main.innerHTML = snap.html;
    if (snap.title) document.title = snap.title;
    var nav = document.querySelector(".tabbar");
    if (nav && snap.tabs) nav.innerHTML = snap.tabs;
    shownId = id;
    try { sessionStorage.setItem("htmx-current-path-for-history", window.location.pathname + window.location.search); } catch (_) { /* ignore */ }
    cleanup();
    window.scrollTo(0, snap.y);
    if (window.htmx) {
      window.htmx.process(main);
      if (nav) window.htmx.process(nav);
    }
    markComplete(main);
    if ((load("rankd-mut") || 0) > (snap.t || 0)) refreshInPlace(id);
    return true;
  }

  // Registered before htmx's own onpopstate (htmx sets it on DOMContentLoaded, after this
  // deferred script ran), so we can take over when we hold a snapshot of the target page.
  // Without one (evicted, other tab…), htmx reloads the page as before.
  window.addEventListener("popstate", function (e) {
    var cur = entry();
    if (!cur || cur.id === shownId) return;
    var snap = load("rankd-snap:" + cur.id);
    if (!snap || typeof snap.html !== "string") return;
    saveSnapshot();
    if (restoreSnapshot(cur.id, snap)) e.stopImmediatePropagation();
  });

  // Full page load of an entry we already know (reload, fallback without snapshot):
  // land where we were once the page has its content.
  (function () {
    if (!wasKnownEntry) return;
    var snap = load("rankd-snap:" + shownId);
    if (!snap || !snap.y) return;
    var go = function () { if (window.scrollY === 0) window.scrollTo(0, snap.y); };
    document.addEventListener("DOMContentLoaded", go, { once: true });
    window.addEventListener("load", go, { once: true });
  })();

  var EDGE = 24;           // px from the screen edge where a gesture may start
  var reduceMotion = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)");
  var edge = null;

  function buildLayer(mode, targetId) {
    var old = document.getElementById("swipe-layer");
    if (old) old.remove();
    var layer = document.createElement("div");
    layer.id = "swipe-layer";
    layer.className = "swipe-layer " + mode;
    layer.setAttribute("aria-hidden", "true");
    layer.setAttribute("hx-disable", "");
    layer.inert = true;
    var dim = document.createElement("div");
    dim.className = "swipe-dim";
    var panel = document.createElement("div");
    panel.className = "swipe-panel";
    var frame = document.createElement("div");
    frame.className = "swipe-frame";
    var page = document.createElement("div");
    page.className = "page";
    var snap = targetId && load("rankd-snap:" + targetId);
    if (snap) {
      // Images are already in the HTTP cache; lazy loading would keep them blank here.
      page.innerHTML = snap.html.replace(/\sloading="lazy"/g, "");
      page.style.transform = "translateY(" + (-snap.y) + "px)";
    }
    frame.appendChild(page);
    panel.appendChild(frame);
    layer.appendChild(panel);
    layer.appendChild(dim);
    document.body.appendChild(layer);
    return { layer: layer, dim: dim, panel: panel, frame: frame };
  }
  function movingParts() {
    return [document.getElementById("main"), document.querySelector(".site-footer")].filter(Boolean);
  }
  function render(g, dx) {
    var w = window.innerWidth;
    var p = Math.max(0, Math.min(1, dx / w));
    if (g.dir === "back") {
      // Current page slides right; the previous one is uncovered with a slight parallax.
      movingParts().forEach(function (el) { el.style.transform = "translateX(" + dx + "px)"; });
      g.els.panel.style.width = dx + "px";
      g.els.frame.style.transform = "translateX(" + (-(w - dx) * 0.3) + "px)";
      g.els.dim.style.width = dx + "px";
      g.els.dim.style.opacity = String(1 - p);
    } else {
      // Next page slides in from the right over the current one, which recedes.
      movingParts().forEach(function (el) { el.style.transform = "translateX(" + (-dx * 0.3) + "px)"; });
      g.els.panel.style.transform = "translateX(" + (w - dx) + "px)";
      g.els.dim.style.width = (w - dx) + "px";
      g.els.dim.style.opacity = String(p);
    }
  }
  function cleanup() {
    movingParts().forEach(function (el) { el.style.removeProperty("transform"); el.style.removeProperty("transition"); });
    var layer = document.getElementById("swipe-layer");
    if (layer) layer.remove();
    document.documentElement.classList.remove("swiping", "swipe-settling");
  }
  function settle(g, complete) {
    var w = window.innerWidth;
    var navigate = function () {
      if (!complete) { cleanup(); return; }
      // The page stays in its final position until the target page is shown (restored
      // from its snapshot, or reloaded). If the history move doesn't happen, put it back.
      var from = shownId;
      var moved = false; // htmx is reloading the page (no snapshot to restore)
      window.addEventListener("popstate", function () { moved = true; }, { once: true });
      window.setTimeout(function () { if (!moved && shownId === from) cleanup(); }, 700);
      if (g.dir === "back") window.history.back(); else window.history.forward();
    };
    if (reduceMotion && reduceMotion.matches) { navigate(); return; }
    document.documentElement.classList.add("swipe-settling");
    render(g, complete ? w : 0);
    window.setTimeout(navigate, 320);
  }

  document.addEventListener("touchstart", function (e) {
    edge = null;
    if (e.touches.length !== 1 || document.documentElement.classList.contains("swipe-settling")) return;
    var s = sheet();
    if (s && s.open) return; // the sheet owns its own gestures
    var t = e.touches[0];
    var cur = entry() || {};
    var dir = t.clientX <= EDGE ? "back" : t.clientX >= window.innerWidth - EDGE ? "forward" : null;
    var target = dir === "back" ? cur.prev : dir === "forward" ? (load("rankd-next") || {})[cur.id] : null;
    if (!dir || !target) return; // nothing to go back / forward to
    if (e.target.closest && e.target.closest(".stars-input, input, textarea, select")) return;
    edge = { dir: dir, target: target, x: t.clientX, y: t.clientY, locked: false, dx: 0, v: 0, t: e.timeStamp };
  }, { passive: true });

  document.addEventListener("touchmove", function (e) {
    if (!edge) return;
    var t = e.touches[0];
    var dx = (t.clientX - edge.x) * (edge.dir === "back" ? 1 : -1);
    var dy = t.clientY - edge.y;
    if (!edge.locked) {
      if (Math.abs(dx) < 10 && Math.abs(dy) < 10) return;
      // Mostly vertical, or moving away from the screen: let the page scroll.
      if (dx <= 0 || Math.abs(dy) > Math.abs(dx)) { edge = null; return; }
      edge.locked = true;
      edge.els = buildLayer(edge.dir, edge.target);
      document.documentElement.classList.add("swiping");
    }
    // Edge gestures win over horizontal scrollers (Discover rows), like on iOS.
    if (e.cancelable) e.preventDefault();
    dx = Math.max(0, Math.min(window.innerWidth, dx));
    var dt = e.timeStamp - edge.t;
    if (dt > 0) edge.v = (dx - edge.dx) / dt;
    edge.dx = dx;
    edge.t = e.timeStamp;
    render(edge, dx);
  }, { passive: false });

  function endEdge(e) {
    var g = edge;
    edge = null;
    if (!g || !g.locked) return;
    // Like UIKit: complete past half the width, or on a quick flick in that direction.
    var complete = e.type === "touchend" && (g.dx > window.innerWidth / 2 || g.v > 0.35);
    settle(g, complete);
  }
  document.addEventListener("touchend", endEdge);
  document.addEventListener("touchcancel", endEdge);

  // ---------------------------------------------------------------- confirmations & helpers
  document.addEventListener("submit", function (e) {
    var msg = e.target.getAttribute && e.target.getAttribute("data-confirm");
    if (msg && !window.confirm(msg)) {
      e.preventDefault();
      e.stopImmediatePropagation();
    }
  }, true);
  document.addEventListener("focusin", function (e) {
    if (e.target.hasAttribute && e.target.hasAttribute("data-select-on-focus")) e.target.select();
  });

  // ---------------------------------------------------------------- htmx integration
  document.addEventListener("htmx:afterSwap", function (e) {
    var target = e.detail.target;
    if (target && target.id === "sheet-body") {
      var s = sheet();
      if (s && !s.open) s.showModal();
    } else if (e.detail.boosted) {
      closeSheet();
      // A new page starts at the top, like a real page load. (htmx's own scrollIntoViewOnBoost
      // is off, so without this the old scroll position carried over and a shorter page
      // opened at its bottom.) Back/forward restores the page's own position instead.
      window.scrollTo(0, 0);
    }
    markComplete(target);
  });
  // Boosted navigation keeps the <head> from the first load, so a home-screen app would
  // keep stale CSS/JS forever after an update. If the asset version changed, reload fully.
  document.addEventListener("htmx:beforeSwap", function (e) {
    if (!e.detail.boosted || !e.detail.xhr) return;
    var m = /app\.css\?v=([A-Za-z0-9]+)/.exec(e.detail.xhr.responseText || "");
    var link = document.querySelector('link[href*="app.css?v="]');
    if (m && link && link.getAttribute("href").split("v=")[1] !== m[1]) {
      e.detail.shouldSwap = false;
      window.location.assign(e.detail.xhr.responseURL || window.location.href);
    }
  });
  // outerHTML swaps (lazy Discover rows) detach the old target: re-check the whole page.
  document.addEventListener("htmx:afterSettle", function () { markComplete(document); });

  document.addEventListener("DOMContentLoaded", function () {
    markComplete(document);
  });
})();
