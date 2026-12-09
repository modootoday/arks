/*
 * arks v2.0 Zero-Node 3-Way K-Merge Conflict Resolver Client (Apache-2.0 OR MIT)
 *
 * Strict-CSP (`default-src 'self'; script-src 'self'`), zero external CDNs,
 * zero dynamic code execution, zero raw HTML injection, zero inline styles (pure DOM construction).
 */
(function () {
  "use strict";

  var conflicts = [];
  var activeIdx = -1;
  var activeOidFilter = "";

  function csrfToken() {
    var meta = document.querySelector('meta[name="arks-csrf"]');
    if (meta && meta.getAttribute("content")) return meta.getAttribute("content");
    var inp = document.querySelector('input[name="_csrf"]');
    return inp ? inp.value : "";
  }

  function apiPrefix() {
    var root = document.getElementById("conflict-resolver-root");
    return (root && root.getAttribute("data-api-prefix")) || "";
  }

  function clearNode(el) {
    while (el && el.firstChild) el.removeChild(el.firstChild);
  }

  function textEl(tag, cls, text) {
    var el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text !== undefined && text !== null) el.textContent = String(text);
    return el;
  }

  function setBanner(msg, isErr) {
    var banner = document.getElementById("conflict-status-banner");
    if (!banner) return;
    banner.textContent = msg;
    banner.className = isErr ? "kg-banner kg-banner-err" : "kg-banner kg-banner-ok";
  }

  function setButtonsDisabled(disabled) {
    ["btn-resolve-ours", "btn-resolve-theirs", "btn-resolve-base", "btn-resolve-custom"].forEach(
      function (id) {
        var btn = document.getElementById(id);
        if (btn) btn.disabled = disabled;
      }
    );
  }

  function renderPanes() {
    var meta = document.getElementById("conflict-active-meta");
    var baseEl = document.getElementById("conflict-pane-base");
    var oursEl = document.getElementById("conflict-pane-ours");
    var theirsEl = document.getElementById("conflict-pane-theirs");
    var editor = document.getElementById("conflict-resolved-input");

    if (activeIdx < 0 || activeIdx >= conflicts.length) {
      if (meta) meta.textContent = "No active conflict selected.";
      if (baseEl) baseEl.textContent = "";
      if (oursEl) oursEl.textContent = "";
      if (theirsEl) theirsEl.textContent = "";
      if (editor) editor.value = "";
      setButtonsDisabled(true);
      return;
    }

    var item = conflicts[activeIdx];
    if (meta) {
      meta.textContent =
        item.path +
        " · " +
        String(item.commit_oid || "").slice(0, 10) +
        " · k-" +
        String(item.change_uid || "").slice(0, 8) +
        " · " +
        (item.kind || "content");
    }
    if (baseEl) baseEl.textContent = item.base !== "" ? item.base : "(absent in common base)";
    if (oursEl) oursEl.textContent = item.ours !== "" ? item.ours : "(deleted on ours side)";
    if (theirsEl) theirsEl.textContent = item.theirs !== "" ? item.theirs : "(deleted on theirs side)";
    if (editor) editor.value = item.markers || item.ours || item.theirs || "";
    setButtonsDisabled(false);
  }

  function renderConflictList() {
    var list = document.getElementById("conflict-list");
    if (!list) return;
    clearNode(list);
    if (!conflicts.length) {
      list.appendChild(textEl("div", "kg-empty", "0 active algebraic conflicts in this repository."));
      activeIdx = -1;
      renderPanes();
      return;
    }
    if (activeIdx < 0 || activeIdx >= conflicts.length) activeIdx = 0;

    conflicts.forEach(function (item, idx) {
      var cls = idx === activeIdx ? "kg-dnd-row kg-drop-target" : "kg-dnd-row";
      var row = textEl("button", cls);
      row.type = "button";
      row.setAttribute("data-commit-oid", item.commit_oid || "");
      row.setAttribute("data-path", item.path || "");
      row.appendChild(textEl("span", "kg-pill kg-pill-conflict", item.kind || "conflict"));
      row.appendChild(textEl("code", "kg-uid", "k-" + String(item.change_uid || "").slice(0, 8)));
      row.appendChild(textEl("code", "kg-oid", String(item.commit_oid || "").slice(0, 8)));
      row.appendChild(textEl("span", "kg-subject", item.path || "(unknown)"));
      row.addEventListener("click", function () {
        activeIdx = idx;
        renderConflictList();
      });
      list.appendChild(row);
    });
    renderPanes();
  }

  function fetchConflicts(oidOverride) {
    var oid = oidOverride !== undefined ? oidOverride : activeOidFilter;
    var url = apiPrefix() + "/api/v1/kinetic/conflicts";
    if (oid) url += "?oid=" + encodeURIComponent(oid);
    fetch(url, { headers: { Accept: "application/json" }, credentials: "same-origin" })
      .then(function (r) {
        return r.json().then(function (data) {
          return { status: r.status, data: data };
        });
      })
      .then(function (res) {
        if (res.status === 200 && res.data && res.data.ok) {
          conflicts = res.data.conflicts || [];
          activeIdx = conflicts.length ? 0 : -1;
          renderConflictList();
          setBanner("Loaded " + conflicts.length + " active conflict(s).", false);
        } else {
          setBanner(
            "Failed to load conflicts (" + res.status + "): " + ((res.data && res.data.error) || "error"),
            true
          );
        }
      })
      .catch(function (err) {
        setBanner("Conflict fetch error: " + String(err), true);
      });
  }

  function resolveActive(strategy) {
    if (activeIdx < 0 || activeIdx >= conflicts.length) return;
    var item = conflicts[activeIdx];
    var editor = document.getElementById("conflict-resolved-input");
    var branchInput = document.getElementById("conflict-target-branch");
    var payload = { commit_oid: item.commit_oid, path: item.path, strategy: strategy };
    if (strategy === "custom") payload.custom_content = editor ? editor.value : "";
    if (branchInput && branchInput.value.trim()) {
      payload.target_branch = branchInput.value.trim();
    }
    var tok = csrfToken();
    if (tok) payload._csrf = tok;
    var headers = { "Content-Type": "application/json", Accept: "application/json" };
    if (tok) headers["X-CSRF-Token"] = tok;

    setButtonsDisabled(true);
    setBanner("Resolving " + item.path + " using '" + strategy + "'...", false);
    fetch(apiPrefix() + "/api/v1/kinetic/conflicts/resolve", {
      method: "POST",
      headers: headers,
      credentials: "same-origin",
      body: JSON.stringify(payload),
    })
      .then(function (r) {
        return r.json().then(function (data) {
          return { status: r.status, data: data };
        });
      })
      .then(function (res) {
        if (res.status === 200 && res.data && res.data.ok) {
          var nextOid = String(res.data.new_commit_oid || "");
          var rem = Number(res.data.remaining_conflicts || 0);
          setBanner(
            "Resolved " + res.data.resolved_path + " -> " + nextOid.slice(0, 10) + " (" + rem + " remaining)",
            false
          );
          activeOidFilter = activeOidFilter && rem > 0 ? nextOid : "";
          fetchConflicts(activeOidFilter);
        } else {
          setButtonsDisabled(false);
          setBanner(
            "Resolve refused (" + res.status + "): " + ((res.data && res.data.error) || "failed"),
            true
          );
        }
      })
      .catch(function (err) {
        setButtonsDisabled(false);
        setBanner("Resolve request error: " + String(err), true);
      });
  }

  document.addEventListener("DOMContentLoaded", function () {
    if (!document.getElementById("conflict-resolver-root")) return;
    var oidParam = new URLSearchParams(window.location.search || "").get("oid");
    if (oidParam) activeOidFilter = oidParam.trim();

    [
      ["btn-resolve-ours", "ours"],
      ["btn-resolve-theirs", "theirs"],
      ["btn-resolve-base", "base"],
      ["btn-resolve-custom", "custom"],
    ].forEach(function (pair) {
      var btn = document.getElementById(pair[0]);
      if (btn) btn.addEventListener("click", function () { resolveActive(pair[1]); });
    });
    var refreshBtn = document.getElementById("btn-conflicts-refresh");
    if (refreshBtn) refreshBtn.addEventListener("click", function () { fetchConflicts(activeOidFilter); });
    fetchConflicts(activeOidFilter);
  });
})();
