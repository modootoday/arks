/* CSP-strict Multi-Session Contention Simulator (illustrative conceptual model). */
(function () {
  "use strict";

  var mount = document.getElementById("arks-contention-sim");
  if (!mount) return;

  var reducedMotion = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  var state = {
    sessions: 12,
    workload: "commit",
    mode: "kinetic",
    playing: !reducedMotion,
    tick: 0
  };

  var WORKLOAD_META = {
    commit: { label: "Concurrent commits", gitSerial: 0.78, arksV1: 0.22, arksV2: 0.12 },
    worktree: { label: "Worktree / workspace spawn", gitSerial: 0.72, arksV1: 0.20, arksV2: 0.10 },
    "ref-update": { label: "Ref updates / push --onto", gitSerial: 0.84, arksV1: 0.18, arksV2: 0.11 }
  };

  var MODE_META = {
    classic: {
      btn: "Arks Core (leases)",
      title: "Arks Core — scoped leases + batch-apply + ref-shard",
      sub: "Same filesystem .git · coordinated worktrees",
      legend: "■ Coordinated lease + batch commit"
    },
    kinetic: {
      btn: "Arks Kinetic",
      title: "Arks Kinetic — in-memory WS + push --onto",
      sub: "0 B disk checkout · lock-free K-Journal · 0 rejects",
      legend: "■ In-memory sandbox + atomic push --onto"
    }
  };

  function el(tag, cls, text) {
    var node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  var header = el("div", "arks-widget-header");
  header.appendChild(el("h3", "arks-widget-title", "Multi-Session Contention Model"));
  header.appendChild(el("span", "arks-widget-badge", "Illustrative conceptual model"));
  mount.appendChild(header);

  var controls = el("div", "arks-widget-controls");

  var modeGroup = el("div", "arks-widget-group");
  modeGroup.setAttribute("role", "group");
  modeGroup.setAttribute("aria-label", "arks concurrency mode");
  ["classic", "kinetic"].forEach(function (m) {
    var active = state.mode === m;
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), MODE_META[m].btn);
    b.type = "button";
    b.dataset.mode = m;
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.mode = m;
      state.tick = 0;
      updateButtons(modeGroup, "mode", m);
      syncA11y();
      draw();
    });
    modeGroup.appendChild(b);
  });
  controls.appendChild(modeGroup);

  var sessionGroup = el("div", "arks-widget-group");
  sessionGroup.setAttribute("role", "group");
  sessionGroup.setAttribute("aria-label", "Concurrent session count");
  [4, 12, 64].forEach(function (n) {
    var active = state.sessions === n;
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), n + " sessions");
    b.type = "button";
    b.dataset.sessions = String(n);
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.sessions = n;
      state.tick = 0;
      updateButtons(sessionGroup, "sessions", String(n));
      syncA11y();
      draw();
    });
    sessionGroup.appendChild(b);
  });
  controls.appendChild(sessionGroup);

  var workGroup = el("div", "arks-widget-group");
  workGroup.setAttribute("role", "group");
  workGroup.setAttribute("aria-label", "Workload type");
  Object.keys(WORKLOAD_META).forEach(function (key) {
    var active = state.workload === key;
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), key);
    b.type = "button";
    b.dataset.workload = key;
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.workload = key;
      state.tick = 0;
      updateButtons(workGroup, "workload", key);
      syncA11y();
      draw();
    });
    workGroup.appendChild(b);
  });
  controls.appendChild(workGroup);

  var actionGroup = el("div", "arks-widget-group");
  actionGroup.setAttribute("role", "group");
  actionGroup.setAttribute("aria-label", "Animation playback controls");
  var playBtn = el("button", "arks-btn", state.playing ? "Pause" : "Play");
  playBtn.type = "button";
  playBtn.setAttribute("aria-pressed", String(state.playing));
  playBtn.addEventListener("click", function () {
    state.playing = !state.playing;
    playBtn.textContent = state.playing ? "Pause" : "Play";
    playBtn.setAttribute("aria-pressed", String(state.playing));
    syncA11y();
    if (state.playing) loop();
  });
  actionGroup.appendChild(playBtn);

  var resetBtn = el("button", "arks-btn", "Reset");
  resetBtn.type = "button";
  resetBtn.addEventListener("click", function () {
    state.tick = 0;
    draw();
  });
  actionGroup.appendChild(resetBtn);
  controls.appendChild(actionGroup);
  mount.appendChild(controls);

  var canvas = el("canvas", "arks-sim-canvas");
  canvas.setAttribute("role", "img");
  mount.appendChild(canvas);

  var liveNote = el("p", "arks-widget-note");
  liveNote.setAttribute("aria-live", "polite");
  mount.appendChild(liveNote);

  function syncA11y() {
    var meta = WORKLOAD_META[state.workload];
    var mm = MODE_META[state.mode];
    var summary =
      state.sessions +
      " sessions (" +
      meta.label +
      "): stock Git serializes on .git/index.lock while " +
      mm.title +
      " runs in parallel (" +
      (state.playing ? "playing" : "paused") +
      ").";
    canvas.setAttribute("aria-label", summary);
    liveNote.textContent =
      "Conceptual illustration (" +
      mm.btn +
      " · " +
      state.sessions +
      " sessions · " +
      meta.label +
      ") — not a synthetic benchmark. See Performance, Stress & resilience, and Arks Kinetic for measured Docker clean-room receipts.";
  }

  function updateButtons(group, key, val) {
    var btns = group.querySelectorAll("button");
    for (var i = 0; i < btns.length; i++) {
      var isAct = btns[i].dataset[key] === val;
      btns[i].classList.toggle("is-active", isAct);
      btns[i].setAttribute("aria-pressed", String(isAct));
    }
  }

  function isDarkTheme() {
    var explicit = document.documentElement.getAttribute("data-theme");
    if (explicit === "dark") return true;
    if (explicit === "light") return false;
    return !!(window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches);
  }

  function draw() {
    var dpr = window.devicePixelRatio || 1;
    var rect = canvas.getBoundingClientRect();
    var w = Math.max(280, Math.floor(rect.width || 680));
    var stacked = w < 560;
    var h = stacked ? 360 : 260;
    if (canvas.width !== w * dpr || canvas.height !== h * dpr) {
      canvas.width = w * dpr;
      canvas.height = h * dpr;
    }
    var ctx = canvas.getContext("2d");
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    var dark = isDarkTheme();
    var bg = dark ? "#0d1117" : "#ffffff";
    var fg = dark ? "#e6edf3" : "#1f2328";
    var muted = dark ? "#8b949e" : "#59636e";
    var stall = dark ? "#f85149" : "#cf222e";
    var work = dark ? "#58a6ff" : "#0969da";
    var ok = state.mode === "kinetic"
      ? (dark ? "#d2a8ff" : "#8250df")
      : (dark ? "#3fb950" : "#1a7f37");
    var trackBg = dark ? "#161b22" : "#f6f8fa";

    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, w, h);

    var meta = WORKLOAD_META[state.workload];
    var mm = MODE_META[state.mode];
    var lanes = Math.min(stacked ? 6 : 8, state.sessions);
    var padX = 14;
    var progress = (state.tick % 180) / 180;
    var arksDur = state.mode === "kinetic" ? meta.arksV2 + 0.08 : meta.arksV1 + 0.14;
    var stagger = state.mode === "kinetic" ? 0.02 : 0.06;

    if (stacked) {
      var barW = w - padX * 2;
      var secH = Math.floor((h - 24) / 2);

      ctx.font = "600 12px -apple-system, BlinkMacSystemFont, sans-serif";
      ctx.fillStyle = fg;
      ctx.fillText("Stock Git — .git/index.lock serialization", padX, 20);
      ctx.font = "11px ui-monospace, SFMono-Regular, Menlo, monospace";
      ctx.fillStyle = muted;
      ctx.fillText(state.sessions + " sessions · " + meta.label, padX, 36);

      var topY1 = 46;
      var rowH1 = Math.floor((secH - 64) / lanes);
      for (var i = 0; i < lanes; i++) {
        var y1 = topY1 + i * rowH1;
        var bh1 = Math.max(7, rowH1 - 5);
        ctx.fillStyle = trackBg;
        ctx.fillRect(padX, y1, barW, bh1);
        var slotStart = (i / lanes) * meta.gitSerial;
        var slotWidth = (1 / lanes) * meta.gitSerial;
        var waitEnd = Math.min(progress, slotStart);
        if (waitEnd > 0) {
          ctx.fillStyle = stall;
          ctx.fillRect(padX, y1, barW * waitEnd, bh1);
        }
        if (progress > slotStart) {
          var runW = Math.min(progress - slotStart, slotWidth);
          ctx.fillStyle = work;
          ctx.fillRect(padX + barW * slotStart, y1, barW * runW, bh1);
        }
      }
      ctx.font = "11px -apple-system, BlinkMacSystemFont, sans-serif";
      ctx.fillStyle = stall;
      ctx.fillText("■ Lock wait / retry", padX, secH - 4);
      ctx.fillStyle = work;
      ctx.fillText("■ Serialized write", padX + 128, secH - 4);

      var base2 = secH + 14;
      ctx.font = "600 12px -apple-system, BlinkMacSystemFont, sans-serif";
      ctx.fillStyle = fg;
      ctx.fillText(mm.title, padX, base2 + 14);
      ctx.font = "11px ui-monospace, SFMono-Regular, Menlo, monospace";
      ctx.fillStyle = muted;
      ctx.fillText(mm.sub, padX, base2 + 30);

      var topY2 = base2 + 40;
      var rowH2 = Math.floor((secH - 64) / lanes);
      for (var j = 0; j < lanes; j++) {
        var y2 = topY2 + j * rowH2;
        var bh2 = Math.max(7, rowH2 - 5);
        ctx.fillStyle = trackBg;
        ctx.fillRect(padX, y2, barW, bh2);
        var arksStart = (j % 2) * stagger;
        if (progress > arksStart) {
          var doneW = Math.min(progress - arksStart, arksDur);
          ctx.fillStyle = ok;
          ctx.fillRect(padX + barW * arksStart, y2, barW * doneW, bh2);
        }
      }
      ctx.font = "11px -apple-system, BlinkMacSystemFont, sans-serif";
      ctx.fillStyle = ok;
      ctx.fillText(mm.legend, padX, h - 10);
      return;
    }

    var split = Math.floor(w / 2);
    var colW = split - padX * 2;

    ctx.font = "600 13px -apple-system, BlinkMacSystemFont, sans-serif";
    ctx.fillStyle = fg;
    ctx.fillText("Stock Git — .git/index.lock serialization", padX, 24);
    ctx.fillText(mm.title, split + padX, 24);

    ctx.font = "11px ui-monospace, SFMono-Regular, Menlo, monospace";
    ctx.fillStyle = muted;
    ctx.fillText(state.sessions + " sessions · " + meta.label, padX, 42);
    ctx.fillText(mm.sub, split + padX, 42);

    var topY = 58;
    var rowH = Math.floor((h - topY - 26) / lanes);

    for (var k = 0; k < lanes; k++) {
      var y = topY + k * rowH;
      var barH = Math.max(8, rowH - 7);

      ctx.fillStyle = trackBg;
      ctx.fillRect(padX, y, colW, barH);
      var sStart = (k / lanes) * meta.gitSerial;
      var sWidth = (1 / lanes) * meta.gitSerial;
      var wEnd = Math.min(progress, sStart);
      if (wEnd > 0) {
        ctx.fillStyle = stall;
        ctx.fillRect(padX, y, colW * wEnd, barH);
      }
      if (progress > sStart) {
        var rW = Math.min(progress - sStart, sWidth);
        ctx.fillStyle = work;
        ctx.fillRect(padX + colW * sStart, y, colW * rW, barH);
      }

      ctx.fillStyle = trackBg;
      ctx.fillRect(split + padX, y, colW, barH);
      var aStart = (k % 2) * stagger;
      if (progress > aStart) {
        var dW = Math.min(progress - aStart, arksDur);
        ctx.fillStyle = ok;
        ctx.fillRect(split + padX + colW * aStart, y, colW * dW, barH);
      }
    }

    var legY = h - 10;
    ctx.font = "11px -apple-system, BlinkMacSystemFont, sans-serif";
    ctx.fillStyle = stall;
    ctx.fillText("■ Lock wait / retry", padX, legY);
    ctx.fillStyle = work;
    ctx.fillText("■ Serialized write", padX + 125, legY);
    ctx.fillStyle = ok;
    ctx.fillText(mm.legend, split + padX, legY);
  }

  function loop() {
    if (!state.playing) return;
    state.tick += 1;
    draw();
    window.requestAnimationFrame(loop);
  }

  window.addEventListener("resize", draw);
  if (typeof MutationObserver !== "undefined") {
    new MutationObserver(draw).observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"]
    });
  }
  syncA11y();
  draw();
  if (state.playing) loop();
})();
