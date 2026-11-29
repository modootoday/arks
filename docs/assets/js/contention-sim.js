/* CSP-strict Multi-Session Contention Simulator (illustrative conceptual model). */
(function () {
  "use strict";

  var mount = document.getElementById("arks-contention-sim");
  if (!mount) return;

  var reducedMotion = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  var state = {
    sessions: 12,
    workload: "commit",
    playing: !reducedMotion,
    tick: 0
  };

  var WORKLOAD_META = {
    commit: { label: "Concurrent commits", gitSerial: 0.78, arksParallel: 0.22 },
    worktree: { label: "Worktree add / switch", gitSerial: 0.72, arksParallel: 0.20 },
    "ref-update": { label: "Ref updates / pushes", gitSerial: 0.84, arksParallel: 0.18 }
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

  var sessionGroup = el("div", "arks-widget-group");
  [4, 12, 64].forEach(function (n) {
    var b = el("button", "arks-btn" + (state.sessions === n ? " is-active" : ""), n + " sessions");
    b.type = "button";
    b.dataset.sessions = String(n);
    b.addEventListener("click", function () {
      state.sessions = n;
      state.tick = 0;
      updateButtons(sessionGroup, "sessions", String(n));
      draw();
    });
    sessionGroup.appendChild(b);
  });
  controls.appendChild(sessionGroup);

  var workGroup = el("div", "arks-widget-group");
  Object.keys(WORKLOAD_META).forEach(function (key) {
    var b = el("button", "arks-btn" + (state.workload === key ? " is-active" : ""), key);
    b.type = "button";
    b.dataset.workload = key;
    b.addEventListener("click", function () {
      state.workload = key;
      state.tick = 0;
      updateButtons(workGroup, "workload", key);
      draw();
    });
    workGroup.appendChild(b);
  });
  controls.appendChild(workGroup);

  var actionGroup = el("div", "arks-widget-group");
  var playBtn = el("button", "arks-btn", state.playing ? "Pause" : "Play");
  playBtn.type = "button";
  playBtn.addEventListener("click", function () {
    state.playing = !state.playing;
    playBtn.textContent = state.playing ? "Pause" : "Play";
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
  canvas.setAttribute("aria-label", "Conceptual timeline comparing stock Git lock serialization against arks coordinated leases");
  mount.appendChild(canvas);

  mount.appendChild(
    el(
      "p",
      "arks-widget-note",
      "Conceptual illustration only — not a synthetic benchmark. See Performance and the Docker clean-room receipts above for measured numbers."
    )
  );

  function updateButtons(group, key, val) {
    var btns = group.querySelectorAll("button");
    for (var i = 0; i < btns.length; i++) {
      btns[i].classList.toggle("is-active", btns[i].dataset[key] === val);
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
    var w = Math.max(320, Math.floor(rect.width || 680));
    var h = 260;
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
    var ok = dark ? "#3fb950" : "#1a7f37";
    var trackBg = dark ? "#161b22" : "#f6f8fa";

    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, w, h);

    var meta = WORKLOAD_META[state.workload];
    var lanes = Math.min(8, state.sessions);
    var padX = 16;
    var split = Math.floor(w / 2);
    var colW = split - padX * 2;
    var progress = ((state.tick % 180) / 180);

    ctx.font = "600 13px -apple-system, BlinkMacSystemFont, sans-serif";
    ctx.fillStyle = fg;
    ctx.fillText("Stock Git — .git/index.lock serialization", padX, 24);
    ctx.fillText("arks — leases + batch-apply + ref-shard", split + padX, 24);

    ctx.font = "11px ui-monospace, SFMono-Regular, Menlo, monospace";
    ctx.fillStyle = muted;
    ctx.fillText(state.sessions + " sessions · " + meta.label, padX, 42);
    ctx.fillText("Same filesystem .git · coordinated writes", split + padX, 42);

    var topY = 58;
    var rowH = Math.floor((h - topY - 26) / lanes);

    for (var i = 0; i < lanes; i++) {
      var y = topY + i * rowH;
      var barH = Math.max(8, rowH - 7);

      ctx.fillStyle = trackBg;
      ctx.fillRect(padX, y, colW, barH);
      var slotStart = (i / lanes) * meta.gitSerial;
      var slotWidth = (1 / lanes) * meta.gitSerial;
      var waitEnd = Math.min(progress, slotStart);
      if (waitEnd > 0) {
        ctx.fillStyle = stall;
        ctx.fillRect(padX, y, colW * waitEnd, barH);
      }
      if (progress > slotStart) {
        var runW = Math.min(progress - slotStart, slotWidth);
        ctx.fillStyle = work;
        ctx.fillRect(padX + colW * slotStart, y, colW * runW, barH);
      }

      ctx.fillStyle = trackBg;
      ctx.fillRect(split + padX, y, colW, barH);
      var arksStart = (i % 2) * 0.06;
      var arksDur = meta.arksParallel + 0.14;
      if (progress > arksStart) {
        var doneW = Math.min(progress - arksStart, arksDur);
        ctx.fillStyle = ok;
        ctx.fillRect(split + padX + colW * arksStart, y, colW * doneW, barH);
      }
    }

    var legY = h - 10;
    ctx.font = "11px -apple-system, BlinkMacSystemFont, sans-serif";
    ctx.fillStyle = stall;
    ctx.fillText("■ Lock wait / retry", padX, legY);
    ctx.fillStyle = work;
    ctx.fillText("■ Serialized write", padX + 125, legY);
    ctx.fillStyle = ok;
    ctx.fillText("■ Coordinated lease + batch commit", split + padX, legY);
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
  draw();
  if (state.playing) loop();
})();
