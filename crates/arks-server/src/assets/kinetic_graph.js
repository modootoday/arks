/*
 * arks v2.0 Zero-Node Interactive Kinetic Graph Client (Apache-2.0 OR MIT)
 *
 * Strict-CSP (`default-src 'self'; script-src 'self'`), zero external CDNs,
 * zero dynamic code execution, zero raw HTML injection, zero inline styles (pure DOM + SVG + HTML5 Canvas).
 *
 * Capabilities:
 * - Interactive SVG Smartlog DAG with curved parent edges & status badges (<= 80 nodes)
 * - High-performance HTML5 `<canvas>` DAG renderer for 1,000+ commits with
 *   viewport culling, HiDPI scaling, drag-pan, wheel-zoom, and click hit-testing
 *   (auto-enabled when `nodes.length > 80`, with SVG/Canvas toolbar toggle)
 * - Drag-and-drop non-blocking algebraic rebase (`POST /api/v1/kinetic/graph/rebase`)
 * - Click-to-inspect `ChangeUid` evolution & inter-diff (`GET /api/v1/kinetic/evolution/<uid>`)
 * - Visual `K-Journal` undo/restore timeline scrubber (`POST /api/v1/kinetic/graph/undo`)
 */
(function () {
  "use strict";

  var SVG_NS = "http://www.w3.org/2000/svg";
  var CANVAS_AUTO_THRESHOLD = 80;
  var LANE_COLORS = [
    "#8b949e",
    "#58a6ff",
    "#3fb950",
    "#d29922",
    "#bc8cff",
    "#f778ba",
    "#39c5cf",
  ];

  var renderMode = "auto";
  var lastGraphData = null;
  var activeCanvasCleanup = null;

  function csrfToken() {
    var meta = document.querySelector('meta[name="arks-csrf"]');
    if (meta && meta.getAttribute("content")) {
      return meta.getAttribute("content");
    }
    var inp = document.querySelector('input[name="_csrf"]');
    return inp ? inp.value : "";
  }

  function apiPrefix() {
    var root = document.getElementById("kinetic-graph-root");
    return (root && root.getAttribute("data-api-prefix")) || "";
  }

  function clearNode(el) {
    while (el && el.firstChild) {
      el.removeChild(el.firstChild);
    }
  }

  function textEl(tag, cls, text) {
    var el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text !== undefined && text !== null) el.textContent = String(text);
    return el;
  }

  function setStatus(msg, isErr) {
    var banner = document.getElementById("kinetic-status-banner");
    if (!banner) return;
    banner.textContent = msg;
    banner.className = isErr ? "kg-banner kg-banner-err" : "kg-banner kg-banner-ok";
  }

  function postJson(path, payload) {
    var body = Object.assign({}, payload);
    var tok = csrfToken();
    if (tok) body._csrf = tok;
    return fetch(apiPrefix() + path, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        Accept: "application/json",
      },
      credentials: "same-origin",
      body: JSON.stringify(body),
    }).then(function (r) {
      return r.json().then(function (data) {
        return { status: r.status, data: data };
      });
    });
  }

  function cleanupCanvas() {
    if (activeCanvasCleanup) {
      activeCanvasCleanup();
      activeCanvasCleanup = null;
    }
  }

  function effectiveRenderMode(nodes) {
    if (renderMode === "svg" || renderMode === "canvas") {
      return renderMode;
    }
    return nodes.length > CANVAS_AUTO_THRESHOLD ? "canvas" : "svg";
  }

  function formatNodeLabel(n) {
    var badgeParts = [n.short_change_uid, n.short_oid];
    if (n.bookmarks && n.bookmarks.length) {
      badgeParts.push("[" + n.bookmarks.join(",") + "]");
    }
    if (n.has_conflicts) badgeParts.push("[CONFLICT]");
    if (n.is_verified) badgeParts.push("[VERIFIED]");
    if (n.pr_number) {
      badgeParts.push("[PR #" + n.pr_number + " " + (n.pr_state || "open") + "]");
    }
    return badgeParts.join(" ") + " — " + (n.subject || "");
  }

  function buildModeToolbar(nodes, activeMode, canvasControls) {
    var bar = textEl("div", "u-flex u-between u-items-center u-wrap u-gap-2 u-mb-2");
    var hint =
      activeMode === "canvas"
        ? "Canvas mode (" + nodes.length + " commits · drag to pan · wheel to zoom · click node to inspect)"
        : "SVG mode (" + nodes.length + " commits)";
    bar.appendChild(textEl("span", "kg-muted", hint));

    var actions = textEl("div", "u-flex u-gap-1 u-items-center");
    if (activeMode === "canvas" && canvasControls) {
      var zoomIn = textEl("button", "btn kg-btn-sm", "Zoom +");
      zoomIn.type = "button";
      zoomIn.addEventListener("click", canvasControls.zoomIn);
      actions.appendChild(zoomIn);

      var zoomOut = textEl("button", "btn kg-btn-sm", "Zoom -");
      zoomOut.type = "button";
      zoomOut.addEventListener("click", canvasControls.zoomOut);
      actions.appendChild(zoomOut);

      var resetBtn = textEl("button", "btn kg-btn-sm", "Reset View");
      resetBtn.type = "button";
      resetBtn.addEventListener("click", canvasControls.reset);
      actions.appendChild(resetBtn);
    }

    var toggleBtn = textEl(
      "button",
      "btn kg-btn-sm",
      activeMode === "canvas" ? "Switch to SVG" : "Switch to Canvas"
    );
    toggleBtn.type = "button";
    toggleBtn.id = "kinetic-mode-toggle-btn";
    toggleBtn.setAttribute("data-render-mode", activeMode);
    toggleBtn.addEventListener("click", function () {
      renderMode = activeMode === "canvas" ? "svg" : "canvas";
      if (lastGraphData) {
        renderGraph(lastGraphData);
      }
    });
    actions.appendChild(toggleBtn);
    bar.appendChild(actions);
    return bar;
  }

  function renderGraphCanvas(data) {
    cleanupCanvas();
    var host = document.getElementById("kinetic-dag-canvas");
    if (!host) return;
    clearNode(host);

    var nodes = (data && data.nodes) || [];
    if (!nodes.length) {
      host.appendChild(
        textEl("div", "kg-empty", "No commits visible in Kinetic DAG yet.")
      );
      return;
    }

    var rowH = 38;
    var laneW = 22;
    var padX = 24;
    var padY = 24;
    var cssH = 540;
    var cssW = Math.max(host.clientWidth || 760, 360);
    var dpr = Math.min(window.devicePixelRatio || 1, 3);

    var indexByOid = Object.create(null);
    for (var i = 0; i < nodes.length; i++) {
      indexByOid[nodes[i].commit_oid] = i;
    }
    var edges = [];
    for (var j = 0; j < nodes.length; j++) {
      var nd = nodes[j];
      var parents = nd.parents || [];
      for (var p = 0; p < parents.length; p++) {
        var pIdx = indexByOid[parents[p]];
        if (pIdx !== undefined) {
          edges.push({
            childIdx: j,
            parentIdx: pIdx,
            childLane: nd.lane || 0,
            parentLane: nodes[pIdx].lane || 0,
          });
        }
      }
    }

    var zoom = 1.0;
    var offsetX = 0;
    var offsetY = 0;
    var selectedIdx = -1;
    var hoverIdx = -1;
    var dragging = false;
    var moved = false;
    var dragStartX = 0;
    var dragStartY = 0;
    var startOffX = 0;
    var startOffY = 0;
    var rafPending = false;

    var canvas = document.createElement("canvas");
    canvas.id = "kinetic-dag-canvas-el";
    canvas.className = "kg-svg kg-canvas u-pointer";
    canvas.setAttribute("role", "img");
    canvas.setAttribute("aria-label", "Interactive Kinetic Commit Graph Canvas");

    function syncSize() {
      dpr = Math.min(window.devicePixelRatio || 1, 3);
      cssW = Math.max(host.clientWidth || 760, 360);
      canvas.width = Math.round(cssW * dpr);
      canvas.height = Math.round(cssH * dpr);
    }

    function clampCamera() {
      var contentH = (padY * 2 + nodes.length * rowH) * zoom;
      var minOffY = Math.min(0, cssH - contentH - 40);
      if (offsetY > 40) offsetY = 40;
      if (offsetY < minOffY) offsetY = minOffY;
      if (offsetX > 120) offsetX = 120;
      if (offsetX < -600 * zoom) offsetX = -600 * zoom;
    }

    function nodeColor(n) {
      if (n.has_conflicts) return "#f85149";
      if (n.is_working_copy) return "#d29922";
      if (n.is_trunk) return "#8b949e";
      if (n.is_verified) return "#3fb950";
      return LANE_COLORS[(n.lane || 0) % LANE_COLORS.length];
    }

    function drawFrame() {
      rafPending = false;
      var ctx = canvas.getContext("2d");
      if (!ctx) return;
      clampCamera();

      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, cssW, cssH);

      var computed = window.getComputedStyle(host);
      var textColor = (computed && computed.color) || "#c9d1d9";

      var worldTop = -offsetY / zoom;
      var worldBottom = (cssH - offsetY) / zoom;
      var firstRow = Math.max(0, Math.floor((worldTop - padY) / rowH) - 1);
      var lastRow = Math.min(
        nodes.length - 1,
        Math.ceil((worldBottom - padY) / rowH) + 1
      );

      ctx.save();
      ctx.translate(offsetX, offsetY);
      ctx.scale(zoom, zoom);

      // Pass 1: Viewport-culled curved Bezier parent edges.
      ctx.lineWidth = 2;
      ctx.globalAlpha = 0.72;
      for (var ei = 0; ei < edges.length; ei++) {
        var e = edges[ei];
        var lo = e.childIdx < e.parentIdx ? e.childIdx : e.parentIdx;
        var hi = e.childIdx > e.parentIdx ? e.childIdx : e.parentIdx;
        if (hi < firstRow - 1 || lo > lastRow + 1) continue;

        var x1 = padX + e.childLane * laneW;
        var y1 = padY + e.childIdx * rowH + 14;
        var x2 = padX + e.parentLane * laneW;
        var y2 = padY + e.parentIdx * rowH + 14;
        var midY = (y1 + y2) * 0.5;

        ctx.strokeStyle = LANE_COLORS[e.childLane % LANE_COLORS.length];
        ctx.beginPath();
        ctx.moveTo(x1, y1);
        ctx.bezierCurveTo(x1, midY, x2, midY, x2, y2);
        ctx.stroke();
      }
      ctx.globalAlpha = 1.0;

      // Pass 2: Viewport-culled commit nodes & labels.
      ctx.font = "12px ui-monospace, SFMono-Regular, Menlo, monospace";
      ctx.textBaseline = "middle";
      for (var row = firstRow; row <= lastRow; row++) {
        var n = nodes[row];
        var cx = padX + (n.lane || 0) * laneW;
        var cy = padY + row * rowH + 14;

        if (row === selectedIdx) {
          ctx.fillStyle = "rgba(88, 166, 255, 0.16)";
          ctx.fillRect(4, cy - 16, Math.max(cssW / zoom, 900), 32);
        } else if (row === hoverIdx) {
          ctx.fillStyle = "rgba(128, 128, 128, 0.10)";
          ctx.fillRect(4, cy - 16, Math.max(cssW / zoom, 900), 32);
        }

        var radius = n.is_working_copy ? 8 : 6;
        ctx.beginPath();
        ctx.arc(cx, cy, radius, 0, Math.PI * 2);
        ctx.fillStyle = nodeColor(n);
        ctx.fill();
        ctx.lineWidth = row === selectedIdx ? 2.5 : 1.5;
        ctx.strokeStyle = row === selectedIdx ? "#ffffff" : "#0d1117";
        ctx.stroke();

        ctx.fillStyle = textColor;
        ctx.fillText(formatNodeLabel(n), cx + 16, cy);
      }

      ctx.restore();

      // Compact viewport status HUD (top-right).
      var hud =
        "Rows " +
        (firstRow + 1) +
        "-" +
        (lastRow + 1) +
        " / " +
        nodes.length +
        " · " +
        Math.round(zoom * 100) +
        "%";
      ctx.font = "11px ui-monospace, SFMono-Regular, Menlo, monospace";
      var hudW = ctx.measureText(hud).width + 16;
      ctx.fillStyle = "rgba(13, 17, 23, 0.72)";
      ctx.fillRect(cssW - hudW - 10, 8, hudW, 22);
      ctx.fillStyle = "#e6edf3";
      ctx.textBaseline = "middle";
      ctx.fillText(hud, cssW - hudW - 2, 19);
    }

    function scheduleDraw() {
      if (!rafPending) {
        rafPending = true;
        window.requestAnimationFrame(drawFrame);
      }
    }

    function canvasPoint(ev) {
      var rect = canvas.getBoundingClientRect();
      var scaleX = rect.width ? cssW / rect.width : 1;
      var scaleY = rect.height ? cssH / rect.height : 1;
      return {
        x: (ev.clientX - rect.left) * scaleX,
        y: (ev.clientY - rect.top) * scaleY,
      };
    }

    function hitRow(pt) {
      var gy = (pt.y - offsetY) / zoom;
      var idx = Math.floor((gy - padY + 4) / rowH);
      return idx >= 0 && idx < nodes.length ? idx : -1;
    }

    function applyZoom(factor, anchorX, anchorY) {
      var nextZoom = Math.max(0.4, Math.min(2.5, zoom * factor));
      if (nextZoom === zoom) return;
      var worldX = (anchorX - offsetX) / zoom;
      var worldY = (anchorY - offsetY) / zoom;
      zoom = nextZoom;
      offsetX = anchorX - worldX * zoom;
      offsetY = anchorY - worldY * zoom;
      scheduleDraw();
    }

    canvas.addEventListener("mousedown", function (ev) {
      if (ev.button !== 0) return;
      var pt = canvasPoint(ev);
      dragging = true;
      moved = false;
      dragStartX = pt.x;
      dragStartY = pt.y;
      startOffX = offsetX;
      startOffY = offsetY;
    });

    canvas.addEventListener("mousemove", function (ev) {
      var pt = canvasPoint(ev);
      if (dragging) {
        var dx = pt.x - dragStartX;
        var dy = pt.y - dragStartY;
        if (Math.abs(dx) > 4 || Math.abs(dy) > 4) {
          moved = true;
        }
        offsetX = startOffX + dx;
        offsetY = startOffY + dy;
        scheduleDraw();
      } else {
        var idx = hitRow(pt);
        if (idx !== hoverIdx) {
          hoverIdx = idx;
          scheduleDraw();
        }
      }
    });

    canvas.addEventListener("mouseup", function (ev) {
      if (!dragging) return;
      dragging = false;
      if (!moved) {
        var idx = hitRow(canvasPoint(ev));
        if (idx >= 0) {
          selectedIdx = idx;
          scheduleDraw();
          loadEvolution(nodes[idx].change_uid, nodes[idx].commit_oid);
        }
      }
    });

    canvas.addEventListener("mouseleave", function () {
      dragging = false;
      if (hoverIdx !== -1) {
        hoverIdx = -1;
        scheduleDraw();
      }
    });

    canvas.addEventListener(
      "wheel",
      function (ev) {
        ev.preventDefault();
        var pt = canvasPoint(ev);
        var factor = ev.deltaY < 0 ? 1.12 : 1 / 1.12;
        applyZoom(factor, pt.x, pt.y);
      },
      { passive: false }
    );

    var onResize = function () {
      syncSize();
      scheduleDraw();
    };
    window.addEventListener("resize", onResize);
    activeCanvasCleanup = function () {
      window.removeEventListener("resize", onResize);
    };

    var controls = {
      zoomIn: function () {
        applyZoom(1.2, cssW * 0.5, cssH * 0.5);
      },
      zoomOut: function () {
        applyZoom(1 / 1.2, cssW * 0.5, cssH * 0.5);
      },
      reset: function () {
        zoom = 1.0;
        offsetX = 0;
        offsetY = 0;
        scheduleDraw();
      },
    };

    host.appendChild(buildModeToolbar(nodes, "canvas", controls));
    host.appendChild(canvas);
    syncSize();
    scheduleDraw();
  }

  function renderGraphSvg(data) {
    cleanupCanvas();
    var host = document.getElementById("kinetic-dag-canvas");
    if (!host) return;
    clearNode(host);

    var nodes = (data && data.nodes) || [];
    if (!nodes.length) {
      host.appendChild(
        textEl("div", "kg-empty", "No commits visible in Kinetic DAG yet.")
      );
      return;
    }

    host.appendChild(buildModeToolbar(nodes, "svg", null));

    var rowH = 52;
    var padX = 28;
    var padY = 24;
    var width = 760;
    var height = padY * 2 + nodes.length * rowH;

    var indexByOid = {};
    nodes.forEach(function (n, idx) {
      indexByOid[n.commit_oid] = idx;
    });

    var svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("class", "kg-svg");
    svg.setAttribute("viewBox", "0 0 " + width + " " + height);
    svg.setAttribute("width", "100%");
    svg.setAttribute("height", String(height));

    // Draw parent edges first.
    nodes.forEach(function (n, idx) {
      var x1 = padX + (n.lane || 0) * 26;
      var y1 = padY + idx * rowH + 16;
      (n.parents || []).forEach(function (pOid) {
        var pIdx = indexByOid[pOid];
        if (pIdx === undefined) return;
        var pNode = nodes[pIdx];
        var x2 = padX + (pNode.lane || 0) * 26;
        var y2 = padY + pIdx * rowH + 16;
        var midY = (y1 + y2) / 2;
        var path = document.createElementNS(SVG_NS, "path");
        path.setAttribute(
          "d",
          "M " + x1 + " " + y1 + " C " + x1 + " " + midY + ", " + x2 + " " + midY + ", " + x2 + " " + y2
        );
        path.setAttribute("class", "kg-edge");
        svg.appendChild(path);
      });
    });

    // Draw interactive commit nodes + draggable row targets.
    var draggedOid = null;
    nodes.forEach(function (n, idx) {
      var cx = padX + (n.lane || 0) * 26;
      var cy = padY + idx * rowH + 16;

      var g = document.createElementNS(SVG_NS, "g");
      g.setAttribute("class", "kg-node-group");
      g.setAttribute("data-oid", n.commit_oid);
      g.setAttribute("data-uid", n.change_uid);

      var circle = document.createElementNS(SVG_NS, "circle");
      circle.setAttribute("cx", String(cx));
      circle.setAttribute("cy", String(cy));
      circle.setAttribute("r", n.is_working_copy ? "9" : "7");
      var cClass = "kg-dot";
      if (n.has_conflicts) cClass += " kg-dot-conflict";
      else if (n.is_working_copy) cClass += " kg-dot-wc";
      else if (n.is_trunk) cClass += " kg-dot-trunk";
      else if (n.is_verified) cClass += " kg-dot-verified";
      circle.setAttribute("class", cClass);
      g.appendChild(circle);

      var label = document.createElementNS(SVG_NS, "text");
      label.setAttribute("x", String(cx + 18));
      label.setAttribute("y", String(cy + 4));
      label.setAttribute("class", "kg-label");
      label.textContent = formatNodeLabel(n);
      g.appendChild(label);

      g.addEventListener("click", function () {
        loadEvolution(n.change_uid, n.commit_oid);
      });

      svg.appendChild(g);
    });

    host.appendChild(svg);

    // Accessible drag-and-drop list below SVG for crisp pointer & keyboard rebase.
    var list = textEl("div", "kg-dnd-list");
    nodes.forEach(function (n) {
      var row = textEl("div", "kg-dnd-row");
      row.setAttribute("draggable", n.is_trunk ? "false" : "true");
      row.setAttribute("data-oid", n.commit_oid);

      var glyph = n.is_working_copy ? "@" : n.is_trunk ? "◆" : "○";
      row.appendChild(textEl("span", "kg-glyph", glyph));
      row.appendChild(textEl("code", "kg-uid", n.short_change_uid));
      row.appendChild(textEl("code", "kg-oid", n.short_oid));
      row.appendChild(textEl("span", "kg-subject", n.subject || "(no subject)"));

      if (n.has_conflicts) {
        row.appendChild(textEl("span", "kg-pill kg-pill-conflict", "CONFLICT"));
      }
      if (n.is_verified) {
        row.appendChild(textEl("span", "kg-pill kg-pill-ok", "VERIFIED"));
      }
      (n.bookmarks || []).forEach(function (b) {
        row.appendChild(textEl("span", "kg-pill", b));
      });

      row.addEventListener("click", function () {
        loadEvolution(n.change_uid, n.commit_oid);
      });
      row.addEventListener("dragstart", function (ev) {
        draggedOid = n.commit_oid;
        row.classList.add("kg-dragging");
        if (ev.dataTransfer) {
          ev.dataTransfer.setData("text/plain", n.commit_oid);
        }
      });
      row.addEventListener("dragend", function () {
        row.classList.remove("kg-dragging");
      });
      row.addEventListener("dragover", function (ev) {
        ev.preventDefault();
        row.classList.add("kg-drop-target");
      });
      row.addEventListener("dragleave", function () {
        row.classList.remove("kg-drop-target");
      });
      row.addEventListener("drop", function (ev) {
        ev.preventDefault();
        row.classList.remove("kg-drop-target");
        var src = draggedOid || (ev.dataTransfer ? ev.dataTransfer.getData("text/plain") : "");
        if (!src || src === n.commit_oid) return;
        executeRebase(src, n.commit_oid);
      });

      list.appendChild(row);
    });
    host.appendChild(list);
  }

  function renderGraph(data) {
    lastGraphData = data;
    var nodes = (data && data.nodes) || [];
    if (effectiveRenderMode(nodes) === "canvas") {
      renderGraphCanvas(data);
    } else {
      renderGraphSvg(data);
    }
  }

  function executeRebase(sourceOid, destOid) {
    setStatus("Rebasing " + sourceOid.slice(0, 8) + " onto " + destOid.slice(0, 8) + "...", false);
    postJson("/api/v1/kinetic/graph/rebase", {
      source_oid: sourceOid,
      dest_oid: destOid,
    })
      .then(function (res) {
        if (res.status === 200 && res.data && res.data.ok) {
          var suffix = res.data.has_conflicts ? " (non-blocking conflict recorded)" : " (clean)";
          setStatus(
            "Rebased -> " + String(res.data.new_oid || "").slice(0, 10) + suffix,
            false
          );
          refreshAll();
        } else {
          setStatus(
            "Rebase refused (" + res.status + "): " + ((res.data && res.data.error) || "failed"),
            true
          );
        }
      })
      .catch(function (err) {
        setStatus("Rebase request error: " + String(err), true);
      });
  }

  function renderOpScrubber(ops) {
    var box = document.getElementById("kinetic-op-scrubber");
    if (!box) return;
    clearNode(box);
    if (!ops || !ops.length) {
      box.appendChild(textEl("div", "kg-empty", "No K-Journal operations recorded yet."));
      return;
    }
    ops.forEach(function (op, idx) {
      var item = textEl("div", "kg-op-item");
      item.appendChild(textEl("code", "kg-oid", String(op.op_id || "").slice(0, 10)));
      item.appendChild(textEl("span", "kg-op-desc", op.description || "(op)"));
      item.appendChild(textEl("span", "kg-muted", "@" + (op.actor || "dev")));
      if (idx > 0) {
        var btn = textEl("button", "btn kg-btn-sm", "Restore");
        btn.type = "button";
        btn.addEventListener("click", function () {
          executeUndo({ op_id: op.op_id });
        });
        item.appendChild(btn);
      }
      box.appendChild(item);
    });
  }

  function executeUndo(payload) {
    postJson("/api/v1/kinetic/graph/undo", payload || { steps: 1 })
      .then(function (res) {
        if (res.status === 200 && res.data && res.data.ok) {
          setStatus("K-Journal restored: " + (res.data.description || "undo complete"), false);
          refreshAll();
        } else {
          setStatus(
            "Undo failed (" + res.status + "): " + ((res.data && res.data.error) || "error"),
            true
          );
        }
      })
      .catch(function (err) {
        setStatus("Undo error: " + String(err), true);
      });
  }

  function loadEvolution(changeUid, commitOid) {
    var panel = document.getElementById("kinetic-evolution-panel");
    if (!panel) return;
    clearNode(panel);
    panel.appendChild(textEl("div", "kg-muted", "Loading evolution for k-" + changeUid.slice(0, 8) + "..."));

    fetch(apiPrefix() + "/api/v1/kinetic/evolution/" + encodeURIComponent(changeUid), {
      headers: { Accept: "application/json" },
      credentials: "same-origin",
    })
      .then(function (r) {
        return r.json();
      })
      .then(function (data) {
        clearNode(panel);
        if (!data || !data.ok) {
          panel.appendChild(textEl("div", "kg-empty", "No evolution metadata found."));
          return;
        }
        panel.appendChild(
          textEl(
            "div",
            "kg-evo-head",
            "Change k-" + String(data.change_uid || "").slice(0, 8) + " (" + (data.versions || []).length + " version(s))"
          )
        );
        (data.versions || []).forEach(function (v) {
          var card = textEl("div", "kg-evo-card");
          var isCur = v.commit_oid === commitOid;
          card.appendChild(
            textEl(
              "div",
              "kg-evo-title",
              (isCur ? "[CURRENT] " : "") +
                String(v.commit_oid || "").slice(0, 10) +
                " — " +
                (v.cause || "commit") +
                " — " +
                (v.subject || "")
            )
          );
          if (v.changed_paths && v.changed_paths.length) {
            card.appendChild(
              textEl("div", "kg-muted", "Paths: " + v.changed_paths.join(", "))
            );
          }
          panel.appendChild(card);
        });
        if (data.inter_diff) {
          var pre = textEl("pre", "kg-diff-pre", data.inter_diff);
          panel.appendChild(pre);
        }
      })
      .catch(function (err) {
        clearNode(panel);
        panel.appendChild(textEl("div", "kg-empty", "Evolution load error: " + String(err)));
      });
  }

  function refreshAll() {
    var params = new URLSearchParams(window.location.search || "");
    var limitParam = params.get("limit");
    var url = apiPrefix() + "/api/v1/kinetic/graph";
    if (limitParam && /^\d+$/.test(limitParam)) {
      url += "?limit=" + encodeURIComponent(limitParam);
    }
    fetch(url, {
      headers: { Accept: "application/json" },
      credentials: "same-origin",
    })
      .then(function (r) {
        return r.json();
      })
      .then(function (data) {
        if (data && data.ok) {
          renderGraph(data);
          renderOpScrubber(data.op_log || []);
        }
      })
      .catch(function (err) {
        setStatus("Failed to load Kinetic graph: " + String(err), true);
      });
  }

  document.addEventListener("DOMContentLoaded", function () {
    var root = document.getElementById("kinetic-graph-root");
    if (!root) return;
    var undoBtn = document.getElementById("kinetic-undo-btn");
    if (undoBtn) {
      undoBtn.addEventListener("click", function () {
        executeUndo({ steps: 1 });
      });
    }
    var refreshBtn = document.getElementById("kinetic-refresh-btn");
    if (refreshBtn) {
      refreshBtn.addEventListener("click", refreshAll);
    }
    refreshAll();
  });
})();
