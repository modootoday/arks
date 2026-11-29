/* CSP-strict Interactive Onboarding & Migration Recipe Generator. */
(function () {
  "use strict";

  var mount = document.getElementById("arks-install-builder");
  if (!mount) return;

  var state = { os: "linux", pkg: "shell", adopt: "shim" };

  function el(tag, cls, text) {
    var node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text !== undefined) node.textContent = text;
    return node;
  }

  var header = el("div", "arks-widget-header");
  header.appendChild(el("h3", "arks-widget-title", "Interactive Install & Adoption Recipe"));
  header.appendChild(el("span", "arks-widget-badge", "Single binary · Homebrew, Scoop, Nix + 4 registries"));
  mount.appendChild(header);

  var controls = el("div", "arks-widget-controls");

  var osGroup = el("div", "arks-widget-group");
  osGroup.setAttribute("role", "group");
  osGroup.setAttribute("aria-label", "Operating system");
  [
    ["linux", "Linux / macOS"],
    ["windows", "Windows"]
  ].forEach(function (p) {
    var active = state.os === p[0];
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), p[1]);
    b.type = "button";
    b.dataset.os = p[0];
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.os = p[0];
      syncGroup(osGroup, "os", p[0]);
      render();
    });
    osGroup.appendChild(b);
  });
  controls.appendChild(osGroup);

  var pkgGroup = el("div", "arks-widget-group");
  pkgGroup.setAttribute("role", "group");
  pkgGroup.setAttribute("aria-label", "Package manager");
  [
    ["shell", "Installer"],
    ["brew", "Homebrew"],
    ["scoop", "Scoop"],
    ["nix", "Nix"],
    ["cargo", "Cargo"],
    ["pip", "PyPI"],
    ["npm", "npm"],
    ["gem", "RubyGems"]
  ].forEach(function (p) {
    var active = state.pkg === p[0];
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), p[1]);
    b.type = "button";
    b.dataset.pkg = p[0];
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.pkg = p[0];
      syncGroup(pkgGroup, "pkg", p[0]);
      render();
    });
    pkgGroup.appendChild(b);
  });
  controls.appendChild(pkgGroup);

  var adoptGroup = el("div", "arks-widget-group");
  adoptGroup.setAttribute("role", "group");
  adoptGroup.setAttribute("aria-label", "Adoption mode");
  [
    ["shim", "PATH shims"],
    ["alias", "Shell alias"],
    ["migrate", "Migrate remote"]
  ].forEach(function (p) {
    var active = state.adopt === p[0];
    var b = el("button", "arks-btn" + (active ? " is-active" : ""), p[1]);
    b.type = "button";
    b.dataset.adopt = p[0];
    b.setAttribute("aria-pressed", String(active));
    b.addEventListener("click", function () {
      state.adopt = p[0];
      syncGroup(adoptGroup, "adopt", p[0]);
      render();
    });
    adoptGroup.appendChild(b);
  });
  controls.appendChild(adoptGroup);
  mount.appendChild(controls);

  var codeWrap = el("div", "arks-code-block");
  var pre = el("pre", "arks-code-pre");
  pre.setAttribute("aria-live", "polite");
  var copyBtn = el("button", "arks-copy-btn", "Copy");
  copyBtn.type = "button";
  copyBtn.setAttribute("aria-label", "Copy install recipe to clipboard");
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

  function syncGroup(group, key, val) {
    var btns = group.querySelectorAll("button");
    for (var i = 0; i < btns.length; i++) {
      var isAct = btns[i].dataset[key] === val;
      btns[i].classList.toggle("is-active", isAct);
      btns[i].setAttribute("aria-pressed", String(isAct));
    }
  }

  function installCmd() {
    if (state.pkg === "brew") return "brew install modootoday/tap/arks";
    if (state.pkg === "scoop") {
      return "scoop bucket add modootoday https://github.com/modootoday/scoop-bucket\nscoop install modootoday/arks";
    }
    if (state.pkg === "nix") return "nix profile install github:modootoday/arks";
    if (state.pkg === "cargo") return "cargo install arks";
    if (state.pkg === "pip") return "pip install arks-cli";
    if (state.pkg === "npm") return "npm install -g @modootoday/arks";
    if (state.pkg === "gem") return "gem install arks";
    return state.os === "windows"
      ? "irm https://raw.githubusercontent.com/modootoday/arks/main/scripts/install.ps1 | iex"
      : "curl -fsSL https://raw.githubusercontent.com/modootoday/arks/main/scripts/install.sh | bash";
  }

  function adoptCmd() {
    if (state.adopt === "alias") {
      return state.os === "windows"
        ? "Set-Alias git arks\nSet-Alias gh arks"
        : "alias git=arks\nalias gh=arks";
    }
    if (state.adopt === "migrate") {
      return "arks migrate --from-url https://github.com/org/repo.git";
    }
    return "arks shim install\narks completion --install";
  }

  function render() {
    pre.textContent =
      "# 1. Install the single arks binary\n" +
      installCmd() +
      "\n\n# 2. Verify environment & compatibility\n" +
      "arks doctor --fix\n\n# 3. Adopt in your workflow\n" +
      adoptCmd();
  }

  render();
})();
