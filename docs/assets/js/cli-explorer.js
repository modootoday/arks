/* CSP-strict CLI Personality & Command Router Explorer (with category filters). */
(function () {
  "use strict";

  var mount = document.getElementById("arks-cli-explorer");
  if (!mount) return;

  var dataUrl = mount.getAttribute("data-router-url") || "../assets/data/cli-router.json";
  var state = { personality: "arks", cat: "all", query: "", selectedCmd: "", rows: [] };

  function el(tag, cls, text) {
    var node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  var header = el("div", "arks-widget-header");
  header.appendChild(el("h3", "arks-widget-title", "Interactive CLI Personality Router"));
  header.appendChild(el("span", "arks-widget-badge", "Single binary: arks · 185/185 Core + 22 Kinetic"));
  mount.appendChild(header);

  var controls = el("div", "arks-widget-controls");
  var pGroup = el("div", "arks-widget-group");
  pGroup.setAttribute("role", "group");
  pGroup.setAttribute("aria-label", "CLI personality");
  ["arks", "git", "gh"].forEach(function (p) {
    var active = p === state.personality;
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), "personality: " + p);
    b.type = "button";
    b.dataset.personality = p;
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.personality = p;
      updateActive(pGroup, "personality", p);
      render();
    });
    pGroup.appendChild(b);
  });
  controls.appendChild(pGroup);

  var cGroup = el("div", "arks-widget-group");
  cGroup.setAttribute("role", "group");
  cGroup.setAttribute("aria-label", "Command category");
  [
    ["all", "All"],
    ["git", "Arks Core"],
    ["kinetic", "Arks Kinetic"],
    ["storage", "Storage/LFS"],
    ["forge", "Arks Hub"],
    ["ops", "Arks Serve"],
    ["refuse", "Fail-closed"]
  ].forEach(function (pair) {
    var active = pair[0] === state.cat;
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), pair[1]);
    b.type = "button";
    b.dataset.cat = pair[0];
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.cat = pair[0];
      state.query = "";
      state.selectedCmd = "";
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
  input.placeholder = "Filter commands (e.g. sl --live, absorb, ws spawn, push --onto, sandbox fork, bisect skip, pr merge)";
  input.setAttribute("aria-label", "Filter arks command");
  input.addEventListener("input", function () {
    state.query = input.value.trim().toLowerCase();
    state.selectedCmd = "";
    renderChips();
    render();
  });
  mount.appendChild(input);

  var metaLine = el("p", "arks-explorer-meta", "");
  metaLine.setAttribute("aria-live", "polite");
  mount.appendChild(metaLine);

  var chips = el("div", "arks-explorer-chips");
  chips.setAttribute("role", "group");
  chips.setAttribute("aria-label", "Matching commands");
  mount.appendChild(chips);

  var result = el("div", "arks-explorer-result", "Loading command routes...");
  result.setAttribute("aria-live", "polite");
  mount.appendChild(result);

  function updateActive(group, key, val) {
    var btns = group.querySelectorAll("button");
    for (var i = 0; i < btns.length; i++) {
      var isAct = btns[i].dataset[key] === val;
      btns[i].classList.toggle("is-active", isAct);
      btns[i].setAttribute("aria-pressed", String(isAct));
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

  function activeMatch(matches) {
    if (!matches.length) return null;
    if (state.selectedCmd) {
      for (var i = 0; i < matches.length; i++) {
        if (matches[i].cmd === state.selectedCmd) return matches[i];
      }
    }
    return matches[0];
  }

  function renderChips() {
    chips.textContent = "";
    var matches = filteredRows();
    var current = activeMatch(matches);
    metaLine.textContent = matches.length
      ? "Showing " + matches.length + " matching command" + (matches.length === 1 ? "" : "s") + " — select any chip to inspect:"
      : "0 matching commands";
    matches.forEach(function (row) {
      var isSel = !!(current && current.cmd === row.cmd);
      var c = el("button", "arks-chip" + (isSel ? " is-active" : ""), row.cmd);
      c.type = "button";
      c.setAttribute("aria-pressed", String(isSel));
      c.addEventListener("click", function () {
        state.selectedCmd = row.cmd;
        renderChips();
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

    var match = activeMatch(matches);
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
