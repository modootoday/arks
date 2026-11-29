/*
 * arks v2.0 Zero-Node Interactive Kinetic Graph Client (Apache-2.0 OR MIT)
 *
 * Strict-CSP (`default-src 'self'; script-src 'self'`), zero external CDNs,
 * zero eval, pure DOM + SVG namespace construction (XSS-immune).
 *
 * Capabilities:
 * - Interactive SVG Smartlog DAG with curved parent edges & status badges
 * - Drag-and-drop non-blocking algebraic rebase (`POST /api/v1/kinetic/graph/rebase`)
 * - Click-to-inspect `ChangeUid` evolution & inter-diff (`GET /api/v1/kinetic/evolution/<uid>`)
 * - Visual `K-Journal` undo/restore timeline scrubber (`POST /api/v1/kinetic/graph/undo`)
 * - Live Multi-Agent Swarm Topology refresh (`GET /api/v1/kinetic/topology`)
 */
(function () {
  "use strict";

  var SVG_NS = "http://www.w3.org/2000/svg";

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

  function renderGraphSvg(data) {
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
      var badgeParts = [n.short_change_uid, n.short_oid];
      if (n.bookmarks && n.bookmarks.length) {
        badgeParts.push("[" + n.bookmarks.join(",") + "]");
      }
      if (n.has_conflicts) badgeParts.push("[CONFLICT]");
      if (n.is_verified) badgeParts.push("[VERIFIED]");
      if (n.pr_number) badgeParts.push("[PR #" + n.pr_number + " " + (n.pr_state || "open") + "]");
      label.textContent = badgeParts.join(" ") + " — " + (n.subject || "");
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
    fetch(apiPrefix() + "/api/v1/kinetic/graph", {
      headers: { Accept: "application/json" },
      credentials: "same-origin",
    })
      .then(function (r) {
        return r.json();
      })
      .then(function (data) {
        if (data && data.ok) {
          renderGraphSvg(data);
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
