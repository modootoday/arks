/* CSP-strict CLI Personality & Command Router Explorer (with category filters). */
(function () {
  "use strict";

  var mount = document.getElementById("arks-cli-explorer");
  if (!mount) return;

  var dataUrl = mount.getAttribute("data-router-url") || "../assets/data/cli-router.json";
  var state = { personality: "arks", cat: "all", query: "", rows: [] };

  function el(tag, cls, text) {
    var node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  var header = el("div", "arks-widget-header");
  header.appendChild(el("h3", "arks-widget-title", "Interactive CLI Personality Router"));
  header.appendChild(el("span", "arks-widget-badge", "Single binary: arks · 185/185 Verified"));
  mount.appendChild(header);

  var controls = el("div", "arks-widget-controls");
  var pGroup = el("div", "arks-widget-group");
  ["arks", "git", "gh"].forEach(function (p) {
    var b = el("button", "arks-btn" + (p === state.personality ? " is-active" : ""), "personality: " + p);
    b.type = "button";
    b.dataset.personality = p;
    b.addEventListener("click", function () {
      state.personality = p;
      updateActive(pGroup, "personality", p);
      render();
    });
    pGroup.appendChild(b);
  });
  controls.appendChild(pGroup);

  var cGroup = el("div", "arks-widget-group");
  [
    ["all", "All"],
    ["git", "Git"],
    ["storage", "Storage/LFS"],
    ["forge", "Forge"],
    ["ops", "Serve/Ops"],
    ["refuse", "Fail-closed"]
  ].forEach(function (pair) {
    var b = el("button", "arks-btn" + (pair[0] === state.cat ? " is-active" : ""), pair[1]);
    b.type = "button";
    b.dataset.cat = pair[0];
    b.addEventListener("click", function () {
      state.cat = pair[0];
      state.query = "";
      input.value = "";
      updateActive(cGroup, "cat", pair[0]);
      renderChips();
      render();
    });
    cGroup.appendChild(b);
  });
  controls.appendChild(cGroup);
  mount.appendChild(controls);

  var input = el("input", "arks-explorer-input");
  input.type = "search";
  input.placeholder = "Filter commands (e.g. bisect skip, refs migrate, lfs track, pr merge, lease --json, codespace)";
  input.setAttribute("aria-label", "Filter arks command");
  input.addEventListener("input", function () {
    state.query = input.value.trim().toLowerCase();
    render();
  });
  mount.appendChild(input);

  var chips = el("div", "arks-explorer-chips");
  mount.appendChild(chips);

  var result = el("div", "arks-explorer-result", "Loading command routes...");
  mount.appendChild(result);

  function updateActive(group, key, val) {
    var btns = group.querySelectorAll("button");
    for (var i = 0; i < btns.length; i++) {
      btns[i].classList.toggle("is-active", btns[i].dataset[key] === val);
    }
  }

  function filteredRows() {
    return state.rows.filter(function (r) {
      if (state.cat !== "all" && r.cat !== state.cat) return false;
      if (!state.query) return true;
      return (
        r.cmd.toLowerCase().indexOf(state.query) !== -1 ||
        r.route.toLowerCase().indexOf(state.query) !== -1 ||
        r.note.toLowerCase().indexOf(state.query) !== -1
      );
    });
  }

  function renderChips() {
    chips.textContent = "";
    state.rows
      .filter(function (r) {
        return state.cat === "all" || r.cat === state.cat;
      })
      .forEach(function (row) {
        var c = el("button", "arks-chip", row.cmd);
        c.type = "button";
        c.addEventListener("click", function () {
          input.value = row.cmd;
          state.query = row.cmd.toLowerCase();
          render();
        });
        chips.appendChild(c);
      });
  }

  function render() {
    result.textContent = "";
    if (!state.rows.length) return;
    var matches = filteredRows();
    if (!matches.length) {
      result.appendChild(el("p", "", "No matching sample command. Try another category or run `arks --help`."));
      return;
    }

    var match = matches[0];
    var accepted = match.personalities.indexOf(state.personality) !== -1;

    var inv = el("p", "");
    inv.appendChild(el("strong", "", "Invocation: "));
    inv.appendChild(el("code", "", state.personality + " " + match.cmd));
    result.appendChild(inv);

    var routeP = el("p", "");
    routeP.appendChild(el("strong", "", "Dispatch: "));
    routeP.appendChild(
      document.createTextNode(
        accepted
          ? match.route
          : "Not owned by personality `" + state.personality + "` (use `" + match.personalities.join("` or `") + "`)."
      )
    );
    result.appendChild(routeP);

    var statusP = el("p", "");
    statusP.appendChild(el("strong", "", "Status: "));
    var isRefuse = !accepted || match.status.indexOf("Fail-closed") !== -1;
    statusP.appendChild(
      el("span", isRefuse ? "arks-status-refuse" : "arks-status-verified", accepted ? match.status : "Fail-closed (wrong personality)")
    );
    result.appendChild(statusP);

    var noteP = el("p", "", match.note + " ");
    var link = el("a", "", "Read guide →");
    link.href = match.doc;
    noteP.appendChild(link);
    result.appendChild(noteP);
  }

  fetch(dataUrl)
    .then(function (res) {
      if (!res.ok) throw new Error("HTTP " + res.status);
      return res.json();
    })
    .then(function (rows) {
      state.rows = rows;
      renderChips();
      render();
    })
    .catch(function () {
      result.textContent = "Unable to load cli-router.json. Run `arks --help` locally for the complete command list.";
    });
})();
