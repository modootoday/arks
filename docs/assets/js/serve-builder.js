/* CSP-strict Interactive arks serve Deployment Config Builder. */
(function () {
  "use strict";

  var mount = document.getElementById("arks-serve-builder");
  if (!mount) return;

  var state = {
    mode: "multi",
    ports: "normative",
    ssh: true,
    lfs: true,
    webui: true,
    actions: false,
    disableReg: false,
    output: "cli"
  };

  function el(tag, cls, text) {
    var node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  var header = el("div", "arks-widget-header");
  header.appendChild(el("h3", "arks-widget-title", "Interactive arks serve Config Builder"));
  header.appendChild(el("span", "arks-widget-badge", "Single binary · 0/135 OSV CVEs"));
  mount.appendChild(header);

  var controls = el("div", "arks-widget-controls");

  var modeGroup = el("div", "arks-widget-group");
  modeGroup.setAttribute("role", "group");
  modeGroup.setAttribute("aria-label", "Repository hosting mode");
  [
    ["multi", "Multi-repo (--root)"],
    ["single", "Single repo"]
  ].forEach(function (p) {
    var active = state.mode === p[0];
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), p[1]);
    b.type = "button";
    b.dataset.mode = p[0];
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.mode = p[0];
      syncGroup(modeGroup, "mode", p[0]);
      render();
    });
    modeGroup.appendChild(b);
  });
  controls.appendChild(modeGroup);

  var portGroup = el("div", "arks-widget-group");
  portGroup.setAttribute("role", "group");
  portGroup.setAttribute("aria-label", "Port profile");
  [
    ["normative", "Production (443/22)"],
    ["demo", "Local demo (8080/2222)"]
  ].forEach(function (p) {
    var active = state.ports === p[0];
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), p[1]);
    b.type = "button";
    b.dataset.ports = p[0];
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.ports = p[0];
      syncGroup(portGroup, "ports", p[0]);
      render();
    });
    portGroup.appendChild(b);
  });
  controls.appendChild(portGroup);

  var outGroup = el("div", "arks-widget-group");
  outGroup.setAttribute("role", "group");
  outGroup.setAttribute("aria-label", "Output format");
  [
    ["cli", "CLI"],
    ["caddy", "Caddyfile"],
    ["compose", "docker-compose"]
  ].forEach(function (p) {
    var active = state.output === p[0];
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), p[1]);
    b.type = "button";
    b.dataset.output = p[0];
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.output = p[0];
      syncGroup(outGroup, "output", p[0]);
      render();
    });
    outGroup.appendChild(b);
  });
  controls.appendChild(outGroup);
  mount.appendChild(controls);

  var checks = el("div", "arks-builder-checks");
  [
    ["ssh", "In-process SSH"],
    ["lfs", "Native Git LFS"],
    ["webui", "Embedded SSR Web UI"],
    ["actions", "Local Async Actions (--allow-local-actions)"],
    ["disableReg", "Disable public registration (ARKS_DISABLE_REGISTRATION=1)"]
  ].forEach(function (item) {
    var label = el("label", "arks-builder-check");
    var cb = document.createElement("input");
    cb.type = "checkbox";
    cb.checked = !!state[item[0]];
    cb.addEventListener("change", function () {
      state[item[0]] = cb.checked;
      render();
    });
    label.appendChild(cb);
    label.appendChild(document.createTextNode(item[1]));
    checks.appendChild(label);
  });
  mount.appendChild(checks);

  var codeWrap = el("div", "arks-code-block");
  var pre = el("pre", "arks-code-pre");
  pre.setAttribute("aria-live", "polite");
  var copyBtn = el("button", "arks-copy-btn", "Copy");
  copyBtn.type = "button";
  copyBtn.setAttribute("aria-label", "Copy serve configuration to clipboard");
  copyBtn.addEventListener("click", function () {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(pre.textContent).then(function () {
        copyBtn.textContent = "Copied";
        setTimeout(function () {
          copyBtn.textContent = "Copy";
        }, 1400);
      });
    }
  });
  codeWrap.appendChild(copyBtn);
  codeWrap.appendChild(pre);
  mount.appendChild(codeWrap);

  mount.appendChild(
    el(
      "p",
      "arks-widget-note",
      "Operator edge handles firewall, DNS, and public TLS termination. Adapt shipped templates under deploy/ for production."
    )
  );

  function syncGroup(group, key, val) {
    var btns = group.querySelectorAll("button");
    for (var i = 0; i < btns.length; i++) {
      var isAct = btns[i].dataset[key] === val;
      btns[i].classList.toggle("is-active", isAct);
      btns[i].setAttribute("aria-pressed", String(isAct));
    }
  }

  function buildCli() {
    var prefix = state.disableReg ? "ARKS_DISABLE_REGISTRATION=1 " : "";
    var parts = [prefix + "arks serve"];
    if (state.mode === "multi") {
      parts.push("--root /srv/arks/repos");
    } else {
      parts.push("/srv/arks/my-repo.git");
    }
    parts.push("--listen 127.0.0.1:8080");
    if (state.ssh) {
      parts.push(state.ports === "normative" ? "--ssh-listen 0.0.0.0:22" : "--ssh-listen 127.0.0.1:2222");
    } else {
      parts.push("--no-ssh");
    }
    if (!state.lfs) parts.push("--no-lfs");
    if (!state.webui) parts.push("--no-web-ui");
    if (state.actions) parts.push("--allow-local-actions");
    return parts.join(" \\\n  ");
  }

  function render() {
    var cli = buildCli();
    if (state.output === "cli") {
      var headerNote =
        state.ports === "normative"
          ? "# Place Caddy/nginx TLS (443) in front of 127.0.0.1:8080\n"
          : "# Local loopback demo (HTTP :8080, SSH :2222)\n";
      pre.textContent = headerNote + cli;
    } else if (state.output === "caddy") {
      var siteBlock = state.ports === "normative" ? "git.example.com" : "http://localhost:8080";
      pre.textContent =
        siteBlock +
        " {\n" +
        "  encode zstd gzip\n" +
        "  reverse_proxy 127.0.0.1:8080\n" +
        "}\n" +
        "# Backend process:\n" +
        "# " +
        cli.replace(/\s*\\\n\s*/g, " ");
    } else {
      var cmdArgs = cli
        .replace(/^ARKS_DISABLE_REGISTRATION=1\s+/, "")
        .replace(/^arks\s+/, "")
        .replace(/\s*\\\n\s*/g, " ")
        .split(" ")
        .map(function (t) {
          return '"' + t + '"';
        })
        .join(", ");
      var sshPort = state.ports === "normative" ? '      - "22:22"\n' : '      - "2222:2222"\n';
      var envBlock = state.disableReg
        ? "    environment:\n      - ARKS_DISABLE_REGISTRATION=1\n"
        : "";
      pre.textContent =
        "services:\n" +
        "  arks:\n" +
        "    image: ghcr.io/modootoday/arks:latest\n" +
        "    command: [" +
        cmdArgs +
        "]\n" +
        envBlock +
        "    ports:\n" +
        '      - "127.0.0.1:8080:8080"\n' +
        (state.ssh ? sshPort : "") +
        "    volumes:\n" +
        "      - arks-repos:/srv/arks/repos\n" +
        "volumes:\n" +
        "  arks-repos:";
    }
  }

  render();
})();
