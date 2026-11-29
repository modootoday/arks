(() => {
  'use strict';

  const stage = document.getElementById('arks-hero-stage');
  if (!stage) return;
  const audioBase = (stage.getAttribute('data-audio-base') || '/assets/audio/hero/en').replace(/\/+$/, '');

  const CANONICAL_SVG = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512" class="w-full h-full" role="img" aria-label="arks">
    <defs>
      <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#141c2b"/><stop offset="100%" stop-color="#090d14"/></linearGradient>
      <linearGradient id="goldTop" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#fff4d4"/><stop offset="55%" stop-color="#f2d08b"/><stop offset="100%" stop-color="#cfa056"/></linearGradient>
      <linearGradient id="goldSide" x1="0" y1="0" x2="0" y2="1"><stop offset="0%" stop-color="#9e7438"/><stop offset="100%" stop-color="#5c4018"/></linearGradient>
      <linearGradient id="mobiusLoop" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="#33b4f7"/><stop offset="50%" stop-color="#1d74db"/><stop offset="100%" stop-color="#2ea6f2"/></linearGradient>
      <radialGradient id="underShade" cx="256" cy="366" r="56" gradientUnits="userSpaceOnUse"><stop offset="0%" stop-color="#071326" stop-opacity="0.88"/><stop offset="55%" stop-color="#071326" stop-opacity="0.45"/><stop offset="100%" stop-color="#071326" stop-opacity="0"/></radialGradient>
      <radialGradient id="mobiusOver" cx="256" cy="366" r="120" gradientUnits="userSpaceOnUse"><stop offset="0%" stop-color="#96eeff" stop-opacity="1"/><stop offset="45%" stop-color="#5cd0fc" stop-opacity="0.92"/><stop offset="78%" stop-color="#35aef7" stop-opacity="0.35"/><stop offset="100%" stop-color="#2a94ec" stop-opacity="0"/></radialGradient>
    </defs>
    <rect x="16" y="16" width="480" height="480" rx="112" fill="url(#bg)"/>
    <g transform="translate(0, 14)" opacity="0.95">
      <path d="M184 138 L92 192 L184 246" fill="none" stroke="url(#goldSide)" stroke-width="32" stroke-linecap="round" stroke-linejoin="round"/>
      <path d="M328 138 L420 192 L328 246" fill="none" stroke="url(#goldSide)" stroke-width="32" stroke-linecap="round" stroke-linejoin="round"/>
      <path d="M286 96 L226 276" fill="none" stroke="url(#goldSide)" stroke-width="34" stroke-linecap="round"/>
    </g>
    <path d="M184 138 L92 192 L184 246" fill="none" stroke="url(#goldTop)" stroke-width="32" stroke-linecap="round" stroke-linejoin="round"/>
    <path d="M328 138 L420 192 L328 246" fill="none" stroke="url(#goldTop)" stroke-width="32" stroke-linecap="round" stroke-linejoin="round"/>
    <path d="M286 96 L226 276" fill="none" stroke="url(#goldTop)" stroke-width="34" stroke-linecap="round"/>
    <path d="M164 316 C94 316 94 416 164 416 C218 416 294 316 348 316 C418 316 418 416 348 416 C294 416 218 316 164 316 Z" fill="none" stroke="url(#mobiusLoop)" stroke-width="34" stroke-linejoin="round"/>
    <path d="M348 416 C294 416 218 316 164 316" fill="none" stroke="url(#underShade)" stroke-width="34" stroke-linecap="round"/>
    <path d="M164 416 C218 416 294 316 348 316" fill="none" stroke="url(#mobiusOver)" stroke-width="34" stroke-linecap="round"/>
  </svg>`;

  const flashLogo = document.getElementById('arks-flash-logo');
  if (flashLogo) flashLogo.innerHTML = CANONICAL_SVG;

  const btnCopyAlias = document.getElementById('arks-copy-alias');
  if (btnCopyAlias) {
    btnCopyAlias.addEventListener('click', () => {
      navigator.clipboard?.writeText('alias git=arks').catch(() => {});
      const lbl = document.getElementById('arks-copy-label');
      if (lbl) {
        lbl.textContent = 'Copied';
        setTimeout(() => { lbl.textContent = 'Copy'; }, 1600);
      }
    });
  }

  const qsModal = document.getElementById('arks-qs-modal');
  const btnGetStarted = document.getElementById('arks-btn-start');
  const btnQsClose = document.getElementById('arks-qs-close');
  function openQuickstart() {
    if (!qsModal) return;
    qsModal.classList.remove('arks-hidden');
  }
  function closeQuickstart() {
    if (!qsModal) return;
    qsModal.classList.add('arks-hidden');
  }
  if (btnGetStarted) {
    btnGetStarted.addEventListener('click', e => {
      e.preventDefault();
      openQuickstart();
    });
  }
  if (btnQsClose) btnQsClose.addEventListener('click', closeQuickstart);
  if (qsModal) {
    qsModal.addEventListener('click', e => {
      if (e.target === qsModal) closeQuickstart();
    });
  }
  document.querySelectorAll('.arks-qs-copy').forEach(btn => {
    btn.addEventListener('click', () => {
      const cmd = btn.getAttribute('data-cmd') || '';
      navigator.clipboard?.writeText(cmd).catch(() => {});
      btn.textContent = 'Copied';
      setTimeout(() => { btn.textContent = 'Copy'; }, 1600);
    });
  });

  const COPY_EN = {
    chapters: [
      {
        name: 'INTRO',
        sub: 'Native Rust · Drop-in Git engine',
        title: 'Git built for<br>200 agents at once.',
        desc: 'Keep your existing <code class="arks-mono arks-em-amber">.git</code> folder. Replace <code class="arks-mono">git</code> and <code class="arks-mono">gh</code> with one fast Rust binary.'
      },
      {
        name: 'NATIVE CORE',
        sub: 'Zero wrappers · 100% standard .git',
        title: 'No wrappers.<br>Pure standard .git.',
        desc: 'Objects, packs, refs, and SSH/OpenPGP/X.509 signing work natively, without ever shelling out to <code class="arks-mono">git</code> or <code class="arks-mono">gh</code>.'
      },
      {
        name: 'CONCURRENCY',
        sub: '200 parallel sessions · Same repo',
        title: 'When 200 agents<br>commit together.',
        desc: 'Cloud and local coding agents stage, commit, branch, open PRs, and switch worktrees on the same repository simultaneously.'
      },
      {
        name: 'THE BOTTLENECK',
        sub: 'Standard Git · .git/index.lock blocked',
        title: 'One lock file<br>stops everything.',
        desc: 'Standard Git serializes every writer behind <code class="arks-mono arks-em-rose">.git/index.lock</code>. Retries pile up and your whole agent fleet stalls.'
      },
      {
        name: 'ONE-LINE FIX',
        sub: '$ alias git=arks · 12 parallel lanes',
        title: 'Switch in one line.<br>Open 12 parallel lanes.',
        desc: 'Run <code class="arks-mono">alias git=arks</code> and let leases, batched writes, sharded refs, and a shared index clear the jam.'
      },
      {
        name: 'UNDER THE HOOD',
        sub: '3 layers · Zero lock fights',
        title: 'How arks keeps<br>every commit moving.',
        desc: 'Standard <code class="arks-mono arks-em-amber">.git</code> storage underneath, with <code class="arks-mono">leases, sharded refs, and shared index</code> coordinating parallel writes above.'
      },
      {
        name: 'ONE BINARY',
        sub: 'CLI · Daemon · Self-hosted server',
        title: 'CLI, daemon, and<br>server in one binary.',
        desc: 'Everything ships together: <code class="arks-mono">git</code>/<code class="arks-mono">gh</code> commands, <code class="arks-mono arks-em-amber">arks daemon</code>, and <code class="arks-mono arks-em-amber">arks serve</code> over HTTP and SSH.'
      },
      {
        name: 'GET STARTED',
        sub: 'Clean-room verified · Open source',
        title: 'Keep your repo.<br>Upgrade your engine.',
        desc: 'Start with <code class="arks-mono">alias git=arks</code> today. Standard Git still reads and writes your repo anytime.'
      }
    ],
    cues: [
      { tag: '01 · THE PROBLEM', sub: 'Git was built for one developer, not 200 agents shipping at once.' },
      { tag: '01 · MEET ARKS', sub: 'Meet <span class="arks-em-sky">arks</span>: a drop-in Git engine built for parallel AI teams.' },
      { tag: '02 · NATIVE RUST', sub: 'Written in Rust from scratch. Never calls stock <code class="arks-mono">git</code> or <code class="arks-mono">gh</code>.' },
      { tag: '02 · SAME .GIT', sub: 'Your <code class="arks-mono arks-em-amber">.git</code> folder stays untouched, fully compatible with standard Git.' },
      { tag: '03 · PARALLEL LOAD', sub: '200 agents hit the same repo in Rust, Go, JS, HTML, CSS, and Ruby.' },
      { tag: '03 · SAME SECOND', sub: 'Every session tries to commit, branch, and switch worktrees at once.' },
      { tag: '04 · LOCK WALL', sub: 'Standard Git stalls behind one shared <code class="arks-mono arks-em-rose">.git/index.lock</code> file.' },
      { tag: '04 · GRIDLOCK', sub: 'Commands fail, retries pile up, and the whole fleet waits.' },
      { tag: '05 · ONE LINE', sub: 'The fix: <code class="arks-mono arks-em-sky">$ alias git=arks</code>' },
      { tag: '05 · 12 LANES', sub: '<span class="arks-em-amber">12 parallel lanes</span> open across 3 decks. Everyone moves at once.' },
      { tag: '06 · INSIDE ARKS', sub: 'Splits the bottleneck apart without changing how Git stores history.' },
      { tag: '06 · CORE ENGINE', sub: 'Fine-grained leases · Batched writes · Sharded refs · Shared index.' },
      { tag: '06 · CLEAN DOCKING', sub: 'Each agent lands cleanly. Zero corrupted state, zero lock fights.' },
      { tag: '07 · ONE BINARY', sub: 'One binary: <code class="arks-mono">git</code> · <code class="arks-mono">gh</code> · <code class="arks-mono">arks daemon</code> · <code class="arks-mono">arks serve</code>.' },
      { tag: '07 · VERIFIED', sub: 'Clean-room verified against stock Git for real production workloads.' },
      { tag: '08 · TRY ARKS', sub: 'Keep your repo. Switch in one line. Try <span class="arks-em-amber">arks</span>.' }
    ]
  };

  const DURATION = 120.0;
  const CHAPTERS = [
    { t: 0,   end: 12,  id: 'CH.01', name: '90° TOP-VIEW </>',        sub: 'Canonical silhouette · Native Rust Revision Engine',
      title: 'Your Git repository,<br/>built for the swarm.',
      desc: 'Single binary <code class="mono text-amber-200">arks</code>. Drop-in <code class="mono text-sky-300">git</code> &amp; <code class="mono text-sky-300">gh</code> personalities keeping the exact same <code class="mono text-amber-200">.git</code> on disk.' },
    { t: 12,  end: 26,  id: 'CH.02', name: 'THE MONUMENTAL ARK',      sub: 'Standards-First .git · Objects · Packs · Refs · Index',
      title: 'One massive Ark.<br/>Every revision preserved.',
      desc: 'Full Git object, pack, ref, reftable, LFS &amp; SSH/PGP signing interchange, never spawns stock <code class="mono text-sky-300">git</code> or <code class="mono text-sky-300">gh</code>.' },
    { t: 26,  end: 42,  id: 'CH.03', name: '200 AI AGENTS INBOUND',   sub: 'Concurrent Sessions · Worktrees · Commits · PRs',
      title: 'Hundreds of AI agents,<br/>writing at once.',
      desc: 'Cloud &amp; local agents commit, merge, rebase, open PRs, and move worktrees onto the same repository simultaneously.' },
    { t: 42,  end: 62,  id: 'CH.04', name: 'SINGLE-GATE COLLAPSE',    sub: 'STOCK GIT · .git/index.lock · BLOCKED (0 ops/s)',
      title: 'Stock Git breaks<br/>at a single lockfile.',
      desc: 'Every concurrent writer collides on one serialized <code class="mono text-rose-300">.git/index.lock</code> gate, stalling your entire agent fleet.' },
    { t: 62,  end: 74,  id: 'CH.05', name: 'ALIAS GIT=ARKS',          sub: 'Leases · Batch-Apply · Ref-Shard · Shared-Index',
      title: 'One alias.<br/>Twelve parallel rails.',
      desc: 'Bronze shutters deploy 3-deck parallel bays: product leases, batch-apply, ref-sharding, and N-way shared-index.' },
    { t: 74,  end: 100, id: 'CH.06', name: 'KINETIC ARCHITECTURE',    sub: '3D </> ∞ Core · Same .git · Lease · Ref-Shard · Serve',
      title: 'Inside the Kinetic<br/>Revision Engine.',
      desc: 'Three interlocking tiers (<code class="mono text-amber-200">.git</code> Store, <code class="mono text-sky-300">Lease / Ref-Shard</code>, and <code class="mono text-sky-300">Shared-Index + Forge</code>), powered by one native binary.' },
    { t: 100, end: 110, id: 'CH.07', name: 'COMPLETE PLATFORM',       sub: 'arks CLI · arks daemon · arks serve (HTTP/SSH/Forge/UI)',
      title: 'Client, daemon,<br/>and self-hosted forge.',
      desc: 'One binary covers <code class="mono text-sky-300">git</code>/<code class="mono text-sky-300">gh</code> symmetry, <code class="mono text-amber-200">arks daemon</code>, <code class="mono text-amber-200">arks serve</code> (HTTP/SSH/TLS/Web UI), and <code class="mono text-sky-300">arks agent</code>.' },
    { t: 110, end: 120, id: 'CH.08', name: 'ASCENT TO 90° </>',       sub: 'arks · Agent Revision Kinetic System',
      title: 'Adopt in one line.<br/>Scale to the swarm.',
      desc: 'Start with <code class="mono text-sky-300">alias git=arks</code> &amp; <code class="mono text-sky-300">alias gh=arks</code>. Keep stock Git as a peer anytime.' },
  ];

  // Crisp LED Accent Colors (used on dark carbon-titanium containers & symbolic animal holograms)
  const LANGS = [
    { ext: '.rs',   animal: 'CRAB',      color: [1.00, 0.34, 0.12] },
    { ext: '.go',   animal: 'GOPHER',    color: [0.12, 0.78, 1.00] },
    { ext: '.js',   animal: 'FALCON',    color: [1.00, 0.84, 0.14] },
    { ext: '.html', animal: 'CRANE',     color: [1.00, 0.44, 0.16] },
    { ext: '.css',  animal: 'BUTTERFLY', color: [0.22, 0.56, 1.00] },
    { ext: '.rb',   animal: 'SCARAB',    color: [0.98, 0.14, 0.34] },
  ];

  // ============================================================================
  // 2. MATH & SHARED NAVAL HULL PROFILE (104m Ark)
  // ============================================================================
  const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
  const lerp = (a, b, t) => a + (b - a) * t;
  const smoothstep = (a, b, x) => { const t = clamp((x-a)/(b-a),0,1); return t*t*(3-2*t); };
  const easeOutCubic = t => 1 - Math.pow(1 - clamp(t,0,1), 3);
  const easeInOutQuart = t => { t = clamp(t,0,1); return t<0.5 ? 8*t*t*t*t : 1-Math.pow(-2*t+2,4)/2; };
  const fract = x => x - Math.floor(x);
  const hash1 = n => fract(Math.sin(n * 127.1 + 311.7) * 43758.5453123);

  const v3sub = (a,b) => [a[0]-b[0], a[1]-b[1], a[2]-b[2]];
  const v3add = (a,b) => [a[0]+b[0], a[1]+b[1], a[2]+b[2]];
  const v3scale = (a,s) => [a[0]*s, a[1]*s, a[2]*s];
  const v3lerp = (a,b,t) => [lerp(a[0],b[0],t), lerp(a[1],b[1],t), lerp(a[2],b[2],t)];
  const v3cross = (a,b) => [a[1]*b[2]-a[2]*b[1], a[2]*b[0]-a[0]*b[2], a[0]*b[1]-a[1]*b[0]];
  const v3dot = (a,b) => a[0]*b[0] + a[1]*b[1] + a[2]*b[2];
  const v3norm = a => { const l = Math.hypot(a[0],a[1],a[2]) || 1; return [a[0]/l, a[1]/l, a[2]/l]; };

  function mat4Mul(a, b) {
    const o = new Float32Array(16);
    for (let c=0; c<4; c++) for (let r=0; r<4; r++)
      o[c*4+r] = a[r]*b[c*4] + a[4+r]*b[c*4+1] + a[8+r]*b[c*4+2] + a[12+r]*b[c*4+3];
    return o;
  }
  function mat4Perspective(fovRad, aspect, near, far) {
    const f = 1/Math.tan(fovRad/2), nf = 1/(near-far);
    return new Float32Array([f/aspect,0,0,0, 0,f,0,0, 0,0,(far+near)*nf,-1, 0,0,2*far*near*nf,0]);
  }
  function mat4Ortho(l,r,b,t,n,f) {
    return new Float32Array([2/(r-l),0,0,0, 0,2/(t-b),0,0, 0,0,-2/(f-n),0, -(r+l)/(r-l),-(t+b)/(t-b),-(f+n)/(f-n),1]);
  }
  function mat4LookAt(eye, target, up) {
    const z = v3norm(v3sub(eye, target));
    let x = v3cross(up, z);
    x = Math.hypot(x[0],x[1],x[2]) < 1e-5 ? [1,0,0] : v3norm(x);
    const y = v3cross(z, x);
    return new Float32Array([x[0],y[0],z[0],0, x[1],y[1],z[1],0, x[2],y[2],z[2],0, -v3dot(x,eye),-v3dot(y,eye),-v3dot(z,eye),1]);
  }
  function mat4TRS(tx,ty,tz, rx,ry,rz, sx,sy,sz) {
    const cx=Math.cos(rx), sxr=Math.sin(rx), cy=Math.cos(ry), syr=Math.sin(ry), cz=Math.cos(rz), szr=Math.sin(rz);
    return new Float32Array([
      cy*cz*sx, cy*szr*sx, -syr*sx, 0,
      (cz*sxr*syr-cx*szr)*sy, (cx*cz+sxr*syr*szr)*sy, cy*sxr*sy, 0,
      (cx*cz*syr+sxr*szr)*sz, (cx*syr*szr-cz*sxr)*sz, cx*cy*sz, 0,
      tx, ty, tz, 1
    ]);
  }
  function mat4Invert(m) {
    const inv = new Float32Array(16);
    inv[0]=m[5]*m[10]*m[15]-m[5]*m[11]*m[14]-m[9]*m[6]*m[15]+m[9]*m[7]*m[14]+m[13]*m[6]*m[11]-m[13]*m[7]*m[10];
    inv[4]=-m[4]*m[10]*m[15]+m[4]*m[11]*m[14]+m[8]*m[6]*m[15]-m[8]*m[7]*m[14]-m[12]*m[6]*m[11]+m[12]*m[7]*m[10];
    inv[8]=m[4]*m[9]*m[15]-m[4]*m[11]*m[13]-m[8]*m[5]*m[15]+m[8]*m[7]*m[13]+m[12]*m[5]*m[11]-m[12]*m[7]*m[9];
    inv[12]=-m[4]*m[9]*m[14]+m[4]*m[10]*m[13]+m[8]*m[5]*m[14]-m[8]*m[6]*m[13]-m[12]*m[5]*m[10]+m[12]*m[6]*m[9];
    inv[1]=-m[1]*m[10]*m[15]+m[1]*m[11]*m[14]+m[9]*m[2]*m[15]-m[9]*m[3]*m[14]-m[13]*m[2]*m[11]+m[13]*m[3]*m[10];
    inv[5]=m[0]*m[10]*m[15]-m[0]*m[11]*m[14]-m[8]*m[2]*m[15]+m[8]*m[3]*m[14]+m[12]*m[2]*m[11]-m[12]*m[3]*m[10];
    inv[9]=-m[0]*m[9]*m[15]+m[0]*m[11]*m[13]+m[8]*m[1]*m[15]-m[8]*m[3]*m[13]-m[12]*m[1]*m[11]+m[12]*m[3]*m[9];
    inv[13]=m[0]*m[9]*m[14]-m[0]*m[10]*m[13]-m[8]*m[1]*m[14]+m[8]*m[2]*m[13]+m[12]*m[1]*m[10]-m[12]*m[2]*m[9];
    inv[2]=m[1]*m[6]*m[15]-m[1]*m[7]*m[14]-m[5]*m[2]*m[15]+m[5]*m[3]*m[14]+m[13]*m[2]*m[7]-m[13]*m[3]*m[6];
    inv[6]=-m[0]*m[6]*m[15]+m[0]*m[7]*m[14]+m[4]*m[2]*m[15]-m[4]*m[3]*m[14]-m[12]*m[2]*m[7]+m[12]*m[3]*m[6];
    inv[10]=m[0]*m[5]*m[15]-m[0]*m[7]*m[13]-m[4]*m[1]*m[15]+m[4]*m[3]*m[13]+m[12]*m[1]*m[7]-m[12]*m[3]*m[5];
    inv[14]=-m[0]*m[5]*m[14]+m[0]*m[6]*m[13]+m[4]*m[1]*m[14]-m[4]*m[2]*m[13]-m[12]*m[1]*m[6]+m[12]*m[2]*m[5];
    inv[3]=-m[1]*m[6]*m[11]+m[1]*m[7]*m[10]+m[5]*m[2]*m[11]-m[5]*m[3]*m[10]-m[9]*m[2]*m[7]+m[9]*m[3]*m[6];
    inv[7]=m[0]*m[6]*m[11]-m[0]*m[7]*m[10]-m[4]*m[2]*m[11]+m[4]*m[3]*m[10]+m[8]*m[2]*m[7]-m[8]*m[3]*m[6];
    inv[11]=-m[0]*m[5]*m[11]+m[0]*m[7]*m[9]+m[4]*m[1]*m[11]-m[4]*m[3]*m[9]-m[8]*m[1]*m[7]+m[8]*m[3]*m[5];
    inv[15]=m[0]*m[5]*m[10]-m[0]*m[6]*m[9]-m[4]*m[1]*m[10]+m[4]*m[2]*m[9]+m[8]*m[1]*m[6]-m[8]*m[2]*m[5];
    let det = m[0]*inv[0]+m[1]*inv[4]+m[2]*inv[8]+m[3]*inv[12];
    if (Math.abs(det) < 1e-8) return inv;
    det = 1/det;
    for (let i=0; i<16; i++) inv[i] *= det;
    return inv;
  }

  const ARK_HALF_LEN = 50.0;
  const ARK_MID_LEN  = 27.0;
  const ARK_MAX_W    = 21.5; // Broad, sturdy biblical Ark (43m wide vs 100m long)

  function hullHalfWidth(x) {
    const ax = Math.abs(x);
    if (ax >= ARK_HALF_LEN) return 2.2; // Blunt, sturdy bow/stern stempost (not needle-sharp)
    if (ax <= ARK_MID_LEN) return ARK_MAX_W;
    const u = (ax - ARK_MID_LEN) / (ARK_HALF_LEN - ARK_MID_LEN);
    return 2.2 + (ARK_MAX_W - 2.2) * Math.pow(1.0 - u, 0.78);
  }
  function hullSheerY(x) { return Math.pow(Math.abs(x) / ARK_HALF_LEN, 2.6) * 2.8; }

  // ============================================================================
  // 3. FULL-VIEWPORT 100vw x 100vh RESPONSIVE WEBGL2 SETUP
  // ============================================================================
  const canvas = document.getElementById('arks-stage-canvas');
  const gl = canvas ? canvas.getContext('webgl2', { antialias: true, alpha: false, preserveDrawingBuffer: true }) : null;
  if (!gl) {
    stage.classList.add('arks-no-webgl');
    ['arks-director-dock', 'arks-sound-cta', 'arks-telemetry-chip'].forEach(id => {
      const el = document.getElementById(id);
      if (el) el.classList.add('arks-hidden');
    });
    return;
  }

  const extFloat = gl.getExtension('EXT_color_buffer_float');
  const HDR_INTERNAL = extFloat ? gl.RGBA16F : gl.RGBA8;
  const HDR_TYPE     = extFloat ? gl.HALF_FLOAT : gl.UNSIGNED_BYTE;

  let W = 1440, H = 900;
  let fboScene = null, fboB1A = null, fboB1B = null, fboB2A = null, fboB2B = null;

  function destroyFBO(f) {
    if (!f) return;
    gl.deleteFramebuffer(f.fb);
    gl.deleteTexture(f.tex);
    if (f.rb) gl.deleteRenderbuffer(f.rb);
  }
  function makeFBO(w, h, withDepth) {
    const fb = gl.createFramebuffer();
    gl.bindFramebuffer(gl.FRAMEBUFFER, fb);
    const tex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texImage2D(gl.TEXTURE_2D, 0, HDR_INTERNAL, w, h, 0, gl.RGBA, HDR_TYPE, null);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, tex, 0);
    let rb = null;
    if (withDepth) {
      rb = gl.createRenderbuffer();
      gl.bindRenderbuffer(gl.RENDERBUFFER, rb);
      gl.renderbufferStorage(gl.RENDERBUFFER, gl.DEPTH_COMPONENT24, w, h);
      gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.RENDERBUFFER, rb);
    }
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    return { fb, tex, rb, w, h };
  }

  function resizeViewport() {
    const rect = stage.getBoundingClientRect();
    const cw = Math.max(320, rect.width || window.innerWidth);
    const ch = Math.max(240, rect.height || window.innerHeight);
    const dpr = Math.min(window.devicePixelRatio || 1, cw < 768 ? 1.25 : 1.5);
    W = Math.max(320, Math.floor(cw * dpr));
    H = Math.max(240, Math.floor(ch * dpr));
    canvas.width = W;
    canvas.height = H;
    destroyFBO(fboScene); destroyFBO(fboB1A); destroyFBO(fboB1B); destroyFBO(fboB2A); destroyFBO(fboB2B);
    fboScene = makeFBO(W, H, true);
    fboB1A   = makeFBO(Math.max(1, W >> 1), Math.max(1, H >> 1), false);
    fboB1B   = makeFBO(Math.max(1, W >> 1), Math.max(1, H >> 1), false);
    fboB2A   = makeFBO(Math.max(1, W >> 2), Math.max(1, H >> 2), false);
    fboB2B   = makeFBO(Math.max(1, W >> 2), Math.max(1, H >> 2), false);
  }
  resizeViewport();
  window.addEventListener('resize', resizeViewport);
  if (typeof ResizeObserver !== 'undefined') new ResizeObserver(resizeViewport).observe(stage);

  // 2048x2048 Directional Shadow Map
  const SHADOW_SZ = 2048;
  const shadowFBO = gl.createFramebuffer();
  const shadowTex = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, shadowTex);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.DEPTH_COMPONENT24, SHADOW_SZ, SHADOW_SZ, 0, gl.DEPTH_COMPONENT, gl.UNSIGNED_INT, null);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  gl.bindFramebuffer(gl.FRAMEBUFFER, shadowFBO);
  gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.DEPTH_ATTACHMENT, gl.TEXTURE_2D, shadowTex, 0);
  gl.drawBuffers([gl.NONE]); gl.readBuffer(gl.NONE);
  gl.bindFramebuffer(gl.FRAMEBUFFER, null);

  // ============================================================================
  // 4. DARK CINEMA PROCEDURAL PBR TEXTURES (Rich Aged Cedar, Antique Bronze, Aged Linen)
  // ============================================================================
  function createTex(drawFn, size = 512) {
    const c = document.createElement('canvas'); c.width = size; c.height = size;
    drawFn(c.getContext('2d'), size);
    const tex = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, c);
    gl.generateMipmap(gl.TEXTURE_2D);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.REPEAT);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.REPEAT);
    return tex;
  }

  // Deep Weathered Gopher / Cedar Planks (cinema dark walnut/espresso tone — NO cartoon beige!)
  const texWood = createTex((ctx, S) => {
    ctx.fillStyle = '#29150a';
    ctx.fillRect(0, 0, S, S);
    const rows = 8, rh = S / rows;
    for (let r = 0; r < rows; r++) {
      const y = r * rh;
      const br = 44 + Math.floor(hash1(r * 13.7) * 26);
      const bg = 24 + Math.floor(hash1(r * 17.3) * 14);
      const bb = 12 + Math.floor(hash1(r * 23.1) * 8);
      ctx.fillStyle = `rgb(${br},${bg},${bb})`;
      ctx.fillRect(0, y, S, rh);
      for (let g = 0; g < 44; g++) {
        const gy = y + (g / 44) * rh;
        const a = 0.08 + hash1(r * 99 + g * 3.1) * 0.18;
        ctx.strokeStyle = g % 2 === 0 ? `rgba(10,4,1,${a})` : `rgba(128,76,38,${a * 0.55})`;
        ctx.lineWidth = 1.2 + hash1(g * 7.7) * 1.4;
        ctx.beginPath();
        for (let x = 0; x <= S; x += 32) {
          const w = Math.sin(x * 0.025 + r * 2.1 + g * 0.4) * 2.5;
          if (x === 0) ctx.moveTo(x, gy + w); else ctx.lineTo(x, gy + w);
        }
        ctx.stroke();
      }
      ctx.fillStyle = 'rgba(6,3,1,0.92)'; ctx.fillRect(0, y, S, 3.5);
      const joints = [Math.floor((hash1(r*31.1)*0.45+0.1)*S), Math.floor((hash1(r*57.3)*0.35+0.58)*S)];
      for (const jx of joints) {
        ctx.fillStyle = 'rgba(6,3,1,0.9)'; ctx.fillRect(jx, y, 2.5, rh);
        ctx.fillStyle = 'rgba(15,10,8,0.9)';
        for (const ny of [y + rh*0.25, y + rh*0.75]) {
          ctx.beginPath(); ctx.arc(jx - 8, ny, 2.4, 0, Math.PI*2); ctx.fill();
          ctx.beginPath(); ctx.arc(jx + 10, ny, 2.4, 0, Math.PI*2); ctx.fill();
        }
      }
    }
  });

  // Aged Woven Linen Sail with Woven Canonical arks (</> + Mobius ∞) Emblem!
  const texSail = createTex((ctx, S) => {
    const grd = ctx.createLinearGradient(0, 0, 0, S);
    grd.addColorStop(0, '#cfc2a8'); grd.addColorStop(0.5, '#b8a88a'); grd.addColorStop(1, '#968466');
    ctx.fillStyle = grd; ctx.fillRect(0, 0, S, S);
    ctx.fillStyle = 'rgba(42,30,18,0.08)';
    for (let i = 0; i < S; i += 4) { ctx.fillRect(i, 0, 1, S); ctx.fillRect(0, i, S, 1); }
    for (let x = 0; x < S; x += 64) {
      ctx.fillStyle = 'rgba(45,30,15,0.34)'; ctx.fillRect(x, 0, 2.5, S);
      ctx.fillStyle = 'rgba(245,235,215,0.20)'; ctx.fillRect(x + 2.5, 0, 1.5, S);
    }
    for (let y = 128; y < S; y += 128) { ctx.fillStyle = 'rgba(45,30,15,0.26)'; ctx.fillRect(0, y, S, 6); }

    // Woven Canonical arks Emblem (</> in aged bronze-ink + Mobius ∞ in deep maritime indigo-cyan)
    ctx.save();
    ctx.translate(S * 0.5, S * 0.5);
    ctx.scale(0.52, -0.52); // Flip Y so upright on sail UV
    ctx.translate(-256, -256);
    ctx.lineCap = 'round'; ctx.lineJoin = 'round';
    ctx.strokeStyle = 'rgba(54, 34, 16, 0.42)';
    ctx.lineWidth = 30;
    ctx.beginPath(); ctx.moveTo(184,138); ctx.lineTo(92,192); ctx.lineTo(184,246); ctx.stroke();
    ctx.beginPath(); ctx.moveTo(328,138); ctx.lineTo(420,192); ctx.lineTo(328,246); ctx.stroke();
    ctx.beginPath(); ctx.moveTo(286,96);  ctx.lineTo(226,276); ctx.stroke();
    ctx.strokeStyle = 'rgba(22, 74, 128, 0.46)';
    ctx.lineWidth = 30;
    ctx.beginPath();
    ctx.moveTo(164, 316);
    ctx.bezierCurveTo(94,316, 94,416, 164,416);
    ctx.bezierCurveTo(218,416, 294,316, 348,316);
    ctx.bezierCurveTo(418,316, 418,416, 348,416);
    ctx.bezierCurveTo(294,416, 218,316, 164,316);
    ctx.stroke();
    ctx.restore();
  });

  // Antique Hammered Bronze (#9e7438 -> #5c4018 base with #f2d08b riveted edge highlights)
  const texBronze = createTex((ctx, S) => {
    const grd = ctx.createLinearGradient(0, 0, S, S);
    grd.addColorStop(0, '#a67b3e'); grd.addColorStop(0.5, '#7c5826'); grd.addColorStop(1, '#4f3514');
    ctx.fillStyle = grd; ctx.fillRect(0, 0, S, S);
    for (let i = 0; i < 420; i++) {
      const x = hash1(i*11.3)*S, y = hash1(i*29.7)*S, r = 5 + hash1(i*5.9)*12;
      ctx.fillStyle = i%2===0 ? 'rgba(242,208,139,0.10)' : 'rgba(20,12,4,0.16)';
      ctx.beginPath(); ctx.arc(x, y, r, 0, Math.PI*2); ctx.fill();
    }
    for (let x = 16; x < S; x += 32) {
      for (const y of [22, S - 22]) {
        ctx.fillStyle = 'rgba(18,10,3,0.75)'; ctx.beginPath(); ctx.arc(x+2, y+2, 6, 0, Math.PI*2); ctx.fill();
        ctx.fillStyle = '#e8c47a'; ctx.beginPath(); ctx.arc(x, y, 4.5, 0, Math.PI*2); ctx.fill();
      }
    }
  });

  // ============================================================================
  // 5. CINEMA DARK PBR GLSL ES 3.00 SHADERS
  // ============================================================================
  function compileShader(type, src) {
    const s = gl.createShader(type); gl.shaderSource(s, src); gl.compileShader(s);
    if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s));
    return s;
  }
  function createProgram(vs, fs) {
    const p = gl.createProgram();
    gl.attachShader(p, compileShader(gl.VERTEX_SHADER, vs));
    gl.attachShader(p, compileShader(gl.FRAGMENT_SHADER, fs));
    gl.linkProgram(p);
    if (!gl.getProgramParameter(p, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(p));
    return p;
  }

  const VS_SKY = `#version 300 es
    precision highp float;
    const vec2 P[3] = vec2[](vec2(-1.0,-1.0), vec2(3.0,-1.0), vec2(-1.0,3.0));
    out vec2 vUV;
    void main() { vUV = P[gl_VertexID]*0.5+0.5; gl_Position = vec4(P[gl_VertexID], 0.9999, 1.0); }
  `;
  const FS_SKY = `#version 300 es
    precision highp float;
    in vec2 vUV;
    uniform mat4 uInvVP;
    uniform vec3 uCamPos;
    uniform vec3 uSunDir;
    uniform float uTime;
    uniform float uAlert;
    out vec4 fragColor;

    float hash(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453123); }
    float noise(vec2 p) {
      vec2 i = floor(p), f = fract(p);
      f = f * f * (3.0 - 2.0 * f);
      return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), f.x),
                 mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), f.x), f.y);
    }
    const mat2 ROT = mat2(0.80, -0.60, 0.60, 0.80);
    float fbm(vec2 p) {
      float v = 0.0, a = 0.5;
      for (int i = 0; i < 5; i++) {
        v += a * noise(p);
        p = ROT * p * 2.03 + vec2(1.7, 9.2);
        a *= 0.5;
      }
      return v;
    }

    // Henyey-Greenstein phase function for realistic Mie cloud silver-lining
    float hgPhase(float cosTheta, float g) {
      float g2 = g * g;
      return (1.0 - g2) / (4.0 * 3.14159265 * pow(max(1.0 + g2 - 2.0 * g * cosTheta, 0.001), 1.5));
    }

    void main() {
      vec4 clip = vec4(vUV * 2.0 - 1.0, 1.0, 1.0);
      vec4 world = uInvVP * clip;
      vec3 dir = normalize(world.xyz / world.w - uCamPos);
      float elev = clamp(dir.y, 0.0, 1.0);
      float sunCos = max(dot(dir, uSunDir), 0.0);

      // 1. Physically-Inspired Rayleigh + Mie Golden-Hour Storm Atmosphere
      float optDepth = 1.0 / (elev + 0.14);
      vec3 rayleighZenith  = mix(vec3(0.012, 0.026, 0.068), vec3(0.085, 0.016, 0.026), uAlert * 0.65);
      vec3 rayleighHorizon = mix(vec3(0.11,  0.19,  0.30),  vec3(0.32,  0.065, 0.085), uAlert * 0.60);
      vec3 col = mix(rayleighHorizon, rayleighZenith, pow(elev, 0.48));

      // Warm horizon golden-hour scatter band + Mie forward halo
      float horizonGlow = exp(-abs(dir.y) * 7.5);
      vec3 sunWarm = mix(vec3(1.05, 0.54, 0.22), vec3(1.1, 0.22, 0.18), uAlert * 0.55);
      col += sunWarm * horizonGlow * (0.22 + 0.55 * pow(sunCos, 2.5));
      float mieHalo = hgPhase(sunCos, 0.72) * 0.48 + pow(sunCos, 16.0) * 0.42;
      col += vec3(1.15, 0.68, 0.34) * mieHalo * smoothstep(-0.08, 0.22, dir.y);
      // Crisp HDR Solar Disk + Corona
      col += vec3(3.2, 2.35, 1.55) * smoothstep(0.9982, 0.9995, sunCos);

      // 2. 6-Layer Volumetric Cloud Marching with Beer-Lambert Powder Attenuation
      if (dir.y > 0.008) {
        vec3 cloudAcc = vec3(0.0);
        float trans = 1.0;
        float hg = 0.25 + 1.65 * hgPhase(sunCos, 0.62);
        vec3 sunCol = mix(vec3(1.35, 0.78, 0.42), vec3(1.1, 0.32, 0.24), uAlert * 0.5);
        vec3 ambDark = mix(vec3(0.022, 0.038, 0.072), vec3(0.11, 0.024, 0.034), uAlert * 0.55);

        for (int i = 0; i < 6; i++) {
          float fi = float(i) / 5.0;
          float h = 1.15 + fi * 0.55;
          vec2 p = dir.xz / (dir.y + 0.18) * h + vec2(uTime * 0.011, -uTime * 0.007) * (1.0 + fi * 0.25);
          float base = fbm(p * 1.15);
          float detail = fbm(p * 2.8 + vec2(base * 0.9, -uTime * 0.012));
          float d = smoothstep(0.42, 0.84, base * 0.74 + detail * 0.34) * (1.0 - abs(fi - 0.45) * 1.15);
          if (d > 0.005) {
            // Directional light sample toward sun for 3D volumetric self-shadowing
            vec2 pSun = p + uSunDir.xz * 0.16;
            float dSun = smoothstep(0.42, 0.84, fbm(pSun * 1.15));
            float beer = exp(-dSun * 2.4);
            float powder = 1.0 - exp(-d * 3.8);
            vec3 lit = mix(ambDark, sunCol * hg, clamp(beer * 0.85 + fi * 0.30, 0.0, 1.0)) * (0.55 + 0.65 * powder);
            float stepAlpha = d * 0.42 * smoothstep(0.008, 0.16, dir.y);
            cloudAcc += trans * lit * stepAlpha;
            trans *= (1.0 - stepAlpha);
            if (trans < 0.05) break;
          }
        }
        col = col * trans + cloudAcc;
      }

      // 3. Atmospheric Sea-Mist Horizon Blend
      float mist = exp(-abs(dir.y) * 11.5);
      vec3 mistCol = mix(vec3(0.10, 0.16, 0.25), vec3(0.28, 0.07, 0.08), uAlert * 0.55);
      col = mix(col, mistCol + sunWarm * pow(sunCos, 4.0) * 0.28, mist * 0.62);
      fragColor = vec4(col, 1.0);
    }
  `;

  const VS_SHADOW = `#version 300 es
    precision highp float;
    layout(location=0) in vec3 aPos;
    layout(location=3) in float aMat;
    uniform mat4 uLightVP;
    uniform mat4 uModel;
    uniform float uTime;
    void main() {
      vec3 p = aPos;
      if (aMat > 2.5 && aMat < 3.5) {
        float h = clamp((p.y - 20.0) / 30.0, 0.0, 1.0);
        p.x += sin(p.y * 0.16 + uTime * 3.4 + p.z * 0.12) * 1.15 * h;
      }
      gl_Position = uLightVP * uModel * vec4(p, 1.0);
    }
  `;
  const FS_SHADOW = `#version 300 es
    precision highp float;
    void main() {}
  `;

  const VS_MAIN = `#version 300 es
    precision highp float;
    layout(location=0) in vec3 aPos;
    layout(location=1) in vec3 aNorm;
    layout(location=2) in vec3 aColor;
    layout(location=3) in float aMat;
    layout(location=4) in vec2 aUV;

    uniform mat4 uVP;
    uniform mat4 uModel;
    uniform mat4 uLightVP;
    uniform float uTime;

    out vec3 vWorldPos;
    out vec3 vNormal;
    out vec3 vColor;
    out float vMat;
    out vec2 vUV;
    out vec4 vShadowPos;

    void main() {
      vec3 p = aPos;
      if (aMat > 2.5 && aMat < 3.5) {
        float h = clamp((p.y - 20.0) / 30.0, 0.0, 1.0);
        float w1 = sin(p.y * 0.16 + uTime * 3.4 + p.z * 0.12) * 1.15;
        float w2 = cos(p.z * 0.22 - uTime * 2.5) * 0.55;
        p.x += (w1 + w2) * h;
        p.z += (w1 - w2) * 0.28 * h;
      }
      vec4 wp = uModel * vec4(p, 1.0);
      vWorldPos = wp.xyz;
      vNormal = normalize(mat3(uModel) * aNorm);
      vColor = aColor;
      vMat = aMat;
      vUV = aUV;
      vShadowPos = uLightVP * wp;
      gl_Position = uVP * wp;
    }
  `;

  const FS_MAIN = `#version 300 es
    precision highp float;
    in vec3 vWorldPos;
    in vec3 vNormal;
    in vec3 vColor;
    in float vMat;
    in vec2 vUV;
    in vec4 vShadowPos;

    uniform sampler2D uTexWood;
    uniform sampler2D uTexSail;
    uniform sampler2D uTexBronze;
    uniform sampler2D uShadowMap;

    uniform vec3 uCamPos;
    uniform vec3 uSunDir;
    uniform float uTime;
    uniform float uAlert;
    uniform float uArksPower;
    uniform float uInterior;

    out vec4 fragColor;

    const float PI = 3.14159265359;

    // Jorge Jimenez Interleaved Gradient Noise for jitter-free Poisson shadow rotation
    float ign(vec2 p) {
      return fract(52.9829189 * fract(dot(p, vec2(0.06711056, 0.00583715))));
    }

    // 16-Tap Rotated Poisson-Disk Soft PCF Shadows (eliminates 3x3 grid banding)
    float sampleShadow(vec4 sp, float ndl) {
      vec3 proj = sp.xyz / sp.w * 0.5 + 0.5;
      if (proj.z > 0.999 || proj.x < 0.0 || proj.x > 1.0 || proj.y < 0.0 || proj.y > 1.0) return 1.0;
      float bias = max(0.0020 * (1.0 - ndl), 0.0006);
      const vec2 POISSON[16] = vec2[16](
        vec2(-0.94201624, -0.39906216), vec2( 0.94558609, -0.76890725),
        vec2(-0.09418410, -0.92938870), vec2( 0.34495938,  0.29387760),
        vec2(-0.91588581,  0.45771432), vec2(-0.81544232, -0.87912464),
        vec2(-0.38277543,  0.27676845), vec2( 0.97484398,  0.75648379),
        vec2( 0.44323325, -0.97511554), vec2( 0.53742981, -0.47373420),
        vec2(-0.26496911, -0.41893023), vec2( 0.79197514,  0.19090188),
        vec2(-0.24188840,  0.99706507), vec2(-0.81409955,  0.91437590),
        vec2( 0.19984126,  0.78641367), vec2( 0.14383161, -0.14100790)
      );
      float ang = ign(gl_FragCoord.xy) * 6.2831853;
      mat2 rot = mat2(cos(ang), -sin(ang), sin(ang), cos(ang));
      float spread = 1.9 / 2048.0;
      float sum = 0.0;
      for (int i = 0; i < 16; i++) {
        float d = texture(uShadowMap, proj.xy + (rot * POISSON[i]) * spread).r;
        sum += (proj.z - bias > d) ? 0.12 : 1.0;
      }
      return sum / 16.0;
    }

    // Animated Maritime Ocean Caustics Bounce Pattern
    float causticPattern(vec2 p, float t) {
      vec2 p1 = p * 0.28 + vec2(t * 0.42, -t * 0.31);
      vec2 p2 = p * 0.35 + vec2(-t * 0.36, t * 0.48);
      float w1 = sin(p1.x + sin(p1.y * 1.4 + t)) * cos(p1.y + cos(p1.x * 1.3 - t));
      float w2 = sin(p2.x - cos(p2.y * 1.5 - t)) * cos(p2.y + sin(p2.x * 1.2 + t));
      return pow(clamp(0.5 + 0.5 * (w1 * 0.55 + w2 * 0.45), 0.0, 1.0), 4.0);
    }

    // Christian Schuler's Cotangent Frame (dFdx/dFdy tangent-space normal perturbation without precomputed tangents)
    vec3 perturbNormal(vec3 N, vec3 p, vec2 uv, float h0, float hU, float hV, float strength) {
      vec3 dp1 = dFdx(p);
      vec3 dp2 = dFdy(p);
      vec2 duv1 = dFdx(uv);
      vec2 duv2 = dFdy(uv);
      vec3 dp2perp = cross(dp2, N);
      vec3 dp1perp = cross(N, dp1);
      vec3 T = dp2perp * duv1.x + dp1perp * duv2.x;
      vec3 B = dp2perp * duv1.y + dp1perp * duv2.y;
      float invmax = inversesqrt(max(dot(T, T), dot(B, B)) + 1e-6);
      mat3 TBN = mat3(T * invmax, B * invmax, N);
      vec3 mapN = normalize(vec3((h0 - hU) * strength, (h0 - hV) * strength, 1.0));
      return normalize(TBN * mapN);
    }

    // Cook-Torrance GGX Microfacet PBR BRDF
    float D_GGX(float NoH, float a) {
      float a2 = a * a;
      float d = (NoH * NoH) * (a2 - 1.0) + 1.0;
      return a2 / (PI * d * d + 1e-6);
    }
    float G_SchlickGGX(float NoV, float k) { return NoV / (NoV * (1.0 - k) + k + 1e-6); }
    float G_Smith(float NoV, float NoL, float rough) {
      float r = rough + 1.0;
      float k = (r * r) / 8.0;
      return G_SchlickGGX(NoV, k) * G_SchlickGGX(NoL, k);
    }
    vec3 F_Schlick(float cosTheta, vec3 F0) {
      return F0 + (1.0 - F0) * pow(clamp(1.0 - cosTheta, 0.0, 1.0), 5.0);
    }

    void main() {
      vec3 N = normalize(vNormal);
      if (!gl_FrontFacing) N = -N;
      vec3 V = normalize(uCamPos - vWorldPos);

      vec3 baseCol = vColor;
      float rough = 0.68;
      float metal = 0.0;
      float clearcoat = 0.0;
      float cavityAO = 1.0;
      vec3 emissive = vec3(0.0);

      // Material 0: Aged Gopher Wood + Real-Time Cotangent Normal Mapping + Wet Waterline Clearcoat
      if (vMat < 0.5) {
        vec3 tex = texture(uTexWood, vUV).rgb;
        float h0 = dot(tex, vec3(0.3, 0.59, 0.11));
        float hU = dot(texture(uTexWood, vUV + vec2(0.004, 0.0)).rgb, vec3(0.3, 0.59, 0.11));
        float hV = dot(texture(uTexWood, vUV + vec2(0.0, 0.004)).rgb, vec3(0.3, 0.59, 0.11));
        N = perturbNormal(N, vWorldPos, vUV, h0, hU, hV, 3.1);
        float wet = smoothstep(7.5, 1.8, vWorldPos.y);
        baseCol = tex * vColor * mix(1.08, 0.62, wet);
        rough = mix(0.66, 0.22, wet);
        clearcoat = wet * 0.85;
        cavityAO = mix(0.68, 1.0, smoothstep(0.12, 0.55, h0));
      }
      // Material 1: Bitumen Pitch (wet glossy tar lower hull with clearcoat film)
      else if (vMat < 1.5) {
        float tar = sin(vWorldPos.x * 1.4 + vWorldPos.z * 1.6) * 0.05;
        baseCol = vColor * (0.82 + tar);
        rough = 0.16;
        metal = 0.18;
        clearcoat = 0.90;
      }
      // Material 2: Antique Hammered Gold-Bronze + Rivet Normal Perturbation + Cavity AO
      else if (vMat < 2.5) {
        vec3 tex = texture(uTexBronze, vUV).rgb;
        float h0 = dot(tex, vec3(0.3, 0.59, 0.11));
        float hU = dot(texture(uTexBronze, vUV + vec2(0.004, 0.0)).rgb, vec3(0.3, 0.59, 0.11));
        float hV = dot(texture(uTexBronze, vUV + vec2(0.0, 0.004)).rgb, vec3(0.3, 0.59, 0.11));
        N = perturbNormal(N, vWorldPos, vUV, h0, hU, hV, 3.4);
        baseCol = tex * vColor;
        rough = mix(0.32, 0.18, smoothstep(0.3, 0.8, h0));
        metal = 0.94;
        cavityAO = mix(0.72, 1.0, smoothstep(0.15, 0.65, h0));
        emissive += vec3(0.04, 0.30, 0.52) * uArksPower * 0.22;
      }
      // Material 3: Woven Linen Sail + Cloth Seam Normal Mapping + Golden Subsurface Backlight
      else if (vMat < 3.5) {
        vec3 tex = texture(uTexSail, vUV).rgb;
        float h0 = dot(tex, vec3(0.3, 0.59, 0.11));
        float hU = dot(texture(uTexSail, vUV + vec2(0.005, 0.0)).rgb, vec3(0.3, 0.59, 0.11));
        float hV = dot(texture(uTexSail, vUV + vec2(0.0, 0.005)).rgb, vec3(0.3, 0.59, 0.11));
        N = perturbNormal(N, vWorldPos, vUV, h0, hU, hV, 2.0);
        baseCol = tex * vColor * 0.88;
        rough = 0.86;
        float back = pow(max(dot(-uSunDir, V), 0.0), 2.2);
        emissive += vec3(0.32, 0.19, 0.09) * (0.12 + back * 0.48);
      }
      // Material 4: Controlled HDR Emissive (Brass Lanterns, Cyan Core, Parallel Rail Guides)
      else {
        float pulse = 0.90 + 0.10 * sin(vWorldPos.y * 6.0 - uTime * 7.0);
        emissive = baseCol * 1.95 * pulse;
        baseCol *= 0.18;
      }

      // Physically-Based Cook-Torrance GGX Direct Sun Lighting + Wet Clearcoat Lobe
      float NoV = max(dot(N, V), 0.001);
      float NoL = max(dot(N, uSunDir), 0.0);
      vec3 H = normalize(uSunDir + V);
      float NoH = max(dot(N, H), 0.0);
      float VoH = max(dot(V, H), 0.0);

      vec3 F0 = mix(vec3(0.04), baseCol, metal);
      float a = max(rough * rough, 0.02);
      float NDF = D_GGX(NoH, a);
      float G   = G_Smith(NoV, NoL, rough);
      vec3  F   = F_Schlick(VoH, F0);

      vec3 specBRDF = (NDF * G * F) / (4.0 * NoV * NoL + 0.001);
      if (clearcoat > 0.01) {
        float ccD = D_GGX(NoH, 0.012);
        float ccF = 0.04 + 0.96 * pow(1.0 - VoH, 5.0);
        specBRDF += vec3(ccD * ccF * 0.25 * clearcoat);
      }
      vec3 kD = (vec3(1.0) - F) * (1.0 - metal);
      vec3 diffBRDF = kD * baseCol / PI;

      float shadow = sampleShadow(vShadowPos, NoL);
      vec3 sunRadiance = vec3(3.55, 2.55, 1.72) * (1.0 - uInterior * 0.45);

      // Multi-Scattering Sky + Golden Horizon + Ocean IBL Environment Reflection
      vec3 R = reflect(-V, N);
      float rSun = pow(max(dot(R, uSunDir), 0.0), mix(42.0, 4.0, rough));
      vec3 envHorizon = mix(vec3(0.14, 0.22, 0.34), vec3(0.32, 0.08, 0.09), uAlert * 0.5);
      vec3 envCol = mix(vec3(0.025, 0.055, 0.11), envHorizon, smoothstep(-0.25, 0.12, R.y));
      envCol = mix(envCol, vec3(0.03, 0.07, 0.16), smoothstep(0.12, 0.75, R.y));
      envCol += vec3(1.25, 0.72, 0.35) * rSun * (1.0 - rough * 0.78) * 0.85;
      vec3 envSpec = F_Schlick(NoV, F0) * envCol * (1.0 - rough * 0.68) * 1.35 * cavityAO;
      if (clearcoat > 0.01) {
        envSpec += envCol * (0.04 + 0.96 * pow(1.0 - NoV, 5.0)) * clearcoat * 0.75;
      }

      // Animated Ocean Water Caustics Bounce onto Lower Hull & Overhangs
      vec3 causticBounce = vec3(0.0);
      if (vWorldPos.y < 10.5 && uInterior < 0.8) {
        float cMask = smoothstep(10.5, 1.5, vWorldPos.y) * smoothstep(0.45, -0.6, N.y) * (1.0 - uInterior);
        float cVal = causticPattern(vWorldPos.xz + vWorldPos.y * 0.35, uTime);
        causticBounce = baseCol * vec3(0.18, 0.55, 0.78) * cVal * cMask * 0.95;
      }

      // Warm Interior Brass Lanterns
      vec3 interiorLight = vec3(0.0);
      for (int i = -2; i <= 2; i++) {
        vec3 lp = vec3(float(i) * 14.0, 11.0, 0.0);
        vec3 d = lp - vWorldPos;
        float att = (55.0 + uInterior * 115.0) / (dot(d, d) + 34.0);
        interiorLight += vec3(1.0, 0.58, 0.20) * att * max(dot(N, normalize(d)), 0.22);
      }
      // Central .git Archive Core Cyan Glow
      {
        vec3 dc = vec3(0.0, 7.5, 0.0) - vWorldPos;
        float attc = (28.0 + uArksPower * 72.0) / (dot(dc, dc) + 26.0);
        interiorLight += vec3(0.14, 0.72, 1.05) * attc;
      }
      // Bottleneck Red Alarm at Starboard Single Gate
      if (uAlert > 0.01) {
        vec3 da = vec3(0.0, 6.8, 22.5) - vWorldPos;
        float atta = (uAlert * 95.0) / (dot(da, da) + 24.0);
        float blink = 0.6 + 0.4 * sin(uTime * 16.0);
        interiorLight += vec3(1.2, 0.08, 0.12) * atta * blink;
      }

      // Procedural Structural Contact AO near Deck Floors & Hull Keel
      float deckAO = mix(0.76, 1.0, smoothstep(0.0, 1.4, fract((vWorldPos.y - 3.3) / 4.6) * 4.6));
      float ao = cavityAO * mix(1.0, deckAO, uInterior * 0.85);

      vec3 ambSky = mix(vec3(0.08, 0.13, 0.22), vec3(0.16, 0.12, 0.09), uInterior);
      vec3 ambGnd = vec3(0.025, 0.038, 0.060);
      vec3 ambient = kD * baseCol * mix(ambGnd, ambSky, N.y * 0.5 + 0.5) * ao + envSpec;

      vec3 col = ambient
        + (diffBRDF + specBRDF) * sunRadiance * NoL * shadow
        + causticBounce
        + baseCol * interiorLight * ao
        + emissive;

      // Physically-Inspired Atmospheric Perspective Fog (warm sun-scatter in-scattering!)
      float dist = length(uCamPos - vWorldPos);
      float fogF = 1.0 - exp(-dist * dist * 0.000014);
      float sunScatter = pow(max(dot(-V, uSunDir), 0.0), 4.0);
      vec3 fogCol = mix(vec3(0.06, 0.10, 0.17), vec3(0.20, 0.05, 0.06), uAlert * 0.45)
                  + vec3(0.35, 0.18, 0.08) * sunScatter * (1.0 - uInterior);
      col = mix(col, fogCol, clamp(fogF, 0.0, 0.84));

      fragColor = vec4(col, 1.0);
    }
  `;

  // 6-Wave GPU Gerstner Ocean (Dark Midnight Navy + Crisp Fresnel + Emerald SSS + Subtle Kelvin Wake)
  const VS_OCEAN = `#version 300 es
    precision highp float;
    layout(location=0) in vec3 aPos;
    uniform mat4 uVP;
    uniform float uTime;
    uniform float uSpeed;
    out vec3 vWorldPos;
    out vec3 vNormal;
    out float vCrest;

    void gWave(vec2 xz, vec2 dir, float steep, float wl, float t, inout vec3 dPos, inout vec3 T, inout vec3 B) {
      float k = 6.2831853 / wl;
      float c = sqrt(9.8 / k);
      vec2 d = normalize(dir);
      float f = k * (dot(d, xz) - c * t);
      float a = steep / k;
      float cf = cos(f), sf = sin(f);
      dPos.x += d.x*(a*cf); dPos.y += a*sf; dPos.z += d.y*(a*cf);
      T += vec3(-d.x*d.x*(steep*sf), d.x*(steep*cf), -d.x*d.y*(steep*sf));
      B += vec3(-d.x*d.y*(steep*sf), d.y*(steep*cf), -d.y*d.y*(steep*sf));
    }

    void main() {
      vec3 p = aPos;
      float t = uTime * uSpeed;
      vec3 dPos = vec3(0.0), T = vec3(1,0,0), B = vec3(0,0,1);
      gWave(p.xz, vec2( 1.00,  0.18), 0.16, 68.0, t, dPos, T, B);
      gWave(p.xz, vec2( 0.82, -0.57), 0.13, 38.0, t, dPos, T, B);
      gWave(p.xz, vec2(-0.34,  0.94), 0.10, 22.0, t, dPos, T, B);
      gWave(p.xz, vec2( 0.62,  0.78), 0.08, 13.5, t, dPos, T, B);
      gWave(p.xz, vec2(-0.88, -0.45), 0.06,  8.5, t, dPos, T, B);
      gWave(p.xz, vec2( 0.25, -0.96), 0.05,  5.2, t, dPos, T, B);

      float hullMask = smoothstep(22.0, 42.0, length(vec2(p.x * 0.44, p.z)));
      p += dPos * hullMask;
      p.y -= 1.2;
      vWorldPos = p;
      vNormal = normalize(cross(B, T));
      vCrest = dPos.y * hullMask;
      gl_Position = uVP * vec4(p, 1.0);
    }
  `;

  const FS_OCEAN = `#version 300 es
    precision highp float;
    in vec3 vWorldPos;
    in vec3 vNormal;
    in float vCrest;
    uniform vec3 uCamPos;
    uniform vec3 uSunDir;
    uniform float uTime;
    uniform float uSpeed;
    uniform float uAlert;
    uniform float uArksPower;
    out vec4 fragColor;

    float h21(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453123); }
    float vNoise(vec2 p) {
      vec2 i = floor(p), f = fract(p);
      f = f * f * (3.0 - 2.0 * f);
      return mix(mix(h21(i), h21(i + vec2(1.0, 0.0)), f.x),
                 mix(h21(i + vec2(0.0, 1.0)), h21(i + vec2(1.0, 1.0)), f.x), f.y);
    }
    const mat2 WROT = mat2(0.80, -0.60, 0.60, 0.80);
    float waveFbm(vec2 p) {
      float v = 0.0, a = 0.5;
      for (int i = 0; i < 4; i++) {
        v += a * vNoise(p);
        p = WROT * p * 2.05 + vec2(1.3, 3.7);
        a *= 0.5;
      }
      return v;
    }

    float D_GGX_Water(float NoH, float a) {
      float a2 = a * a;
      float d = NoH * NoH * (a2 - 1.0) + 1.0;
      return a2 / (3.14159265 * d * d + 1e-6);
    }

    void main() {
      float dist = length(uCamPos - vWorldPos);
      // Distance-attenuated multi-octave FBM capillary micro-normals (kills far-field shimmer aliasing!)
      float detailFade = clamp(1.0 - dist / 240.0, 0.12, 1.0);
      vec2 uvA = vWorldPos.xz * 0.24 + vec2(uTime * 0.65 * uSpeed, -uTime * 0.42);
      vec2 uvB = vWorldPos.xz * 0.58 + vec2(-uTime * 0.85, uTime * 0.52 * uSpeed);
      float h0 = waveFbm(uvA) * 0.65 + waveFbm(uvB) * 0.35;
      float hx = waveFbm(uvA + vec2(0.08, 0.0)) * 0.65 + waveFbm(uvB + vec2(0.14, 0.0)) * 0.35;
      float hz = waveFbm(uvA + vec2(0.0, 0.08)) * 0.65 + waveFbm(uvB + vec2(0.0, 0.14)) * 0.35;
      vec3 microN = vec3((h0 - hx) * 1.35 * detailFade, 0.0, (h0 - hz) * 1.35 * detailFade);
      vec3 N = normalize(vNormal + microN);

      vec3 V = normalize(uCamPos - vWorldPos);
      float NoV = max(dot(N, V), 0.001);
      float fresnel = 0.02 + 0.98 * pow(1.0 - NoV, 5.0);

      // Beer-Lambert Deep Ocean Absorption (#040a14 -> #0c2942)
      vec3 deepCol = vec3(0.006, 0.018, 0.044);
      vec3 midCol  = vec3(0.018, 0.082, 0.165);
      vec3 waterCol = mix(deepCol, midCol, smoothstep(-1.5, 1.8, vCrest));

      // Physically-Inspired Emerald-Teal Wave-Crest Subsurface Scattering
      float back = pow(max(dot(V, -uSunDir + N * 0.48), 0.0), 3.4);
      float sss = smoothstep(0.15, 2.1, vCrest + 0.55) * (0.30 + 0.70 * back);
      waterCol += vec3(0.05, 0.48, 0.66) * sss * 0.62;

      // Rich Rayleigh/Mie Golden-Hour Sky Reflection
      vec3 R = reflect(-V, N);
      float rElev = clamp(R.y, 0.0, 1.0);
      float sunRefl = max(dot(R, uSunDir), 0.0);
      vec3 skyHoriz = mix(vec3(0.11, 0.19, 0.30), vec3(0.32, 0.065, 0.085), uAlert * 0.55);
      vec3 skyZen   = mix(vec3(0.012, 0.026, 0.068), vec3(0.085, 0.016, 0.026), uAlert * 0.60);
      vec3 skyCol   = mix(skyHoriz, skyZen, pow(rElev, 0.55));
      skyCol += vec3(1.15, 0.62, 0.28) * (pow(sunRefl, 8.0) * 0.65 + exp(-abs(R.y) * 8.0) * 0.28);

      vec3 col = mix(waterCol, skyCol, clamp(fresnel * 0.92, 0.0, 0.96));

      // Dual-Lobe GGX Microfacet Solar Glitter Path (crisp diamond sparkles + molten gold trail)
      vec3 H = normalize(uSunDir + V);
      float NoH = max(dot(N, H), 0.0);
      float NoL = max(dot(N, uSunDir), 0.0);
      float tightGlint = D_GGX_Water(NoH, 0.016) * 0.032;
      float wideTrail  = D_GGX_Water(NoH, 0.115) * 0.065;
      col += vec3(2.8, 1.85, 1.05) * (tightGlint + wideTrail) * NoL * fresnel;

      // Lacy FBM-Textured Whitecap Foam on Steep Wave Crests
      float foamTex = smoothstep(0.46, 0.78, h0);
      float crestFoam = smoothstep(1.15, 2.35, vCrest) * foamTex * 0.55;
      col = mix(col, vec3(0.76, 0.86, 0.94), crestFoam);

      // Turbulent FBM Kelvin V-Wake
      float dxBow = vWorldPos.x - (-49.0);
      if (dxBow > 0.0) {
        float wakeW = dxBow * 0.355 + 5.5;
        float dEdge = abs(abs(vWorldPos.z) - wakeW);
        float arm = exp(-dEdge * dEdge * 0.075) * exp(-dxBow * 0.0095);
        float chev = 0.5 + 0.5 * sin(dxBow * 0.52 - uTime * 5.8 * uSpeed - abs(vWorldPos.z) * 0.72);
        float foam = arm * (0.30 + 0.70 * chev) * (0.45 + 0.55 * foamTex) * (0.50 + uArksPower * 0.45);
        col = mix(col, vec3(0.62, 0.84, 0.96) * (1.0 + uArksPower * 0.35), clamp(foam * 0.85, 0.0, 0.82));
      }

      // Hull Waterline Lacy Contact Foam
      float dHull = length(vec2(vWorldPos.x * 0.44, vWorldPos.z * 1.02));
      float contact = smoothstep(26.5, 22.0, dHull) * smoothstep(18.0, 21.5, dHull);
      col = mix(col, vec3(0.74, 0.88, 0.96), clamp(contact * foamTex * 0.55, 0.0, 0.65));

      // Atmospheric Perspective Sea-Mist with Golden Sun In-Scattering
      float fogF = 1.0 - exp(-dist * dist * 0.000014);
      float sunScatter = pow(max(dot(-V, uSunDir), 0.0), 4.0);
      vec3 fogCol = mix(vec3(0.06, 0.10, 0.17), vec3(0.20, 0.05, 0.06), uAlert * 0.45)
                  + vec3(0.35, 0.18, 0.08) * sunScatter;
      col = mix(col, fogCol, clamp(fogF, 0.0, 0.94));
      fragColor = vec4(col, 1.0);
    }
  `;

  // Dark Carbon-Titanium Drones & Sleek Neon-Edge Hardware Containers (NO pastel toy blocks!)
  const VS_INST = `#version 300 es
    precision highp float;
    layout(location=0) in vec3 aPos;
    layout(location=1) in vec3 aNorm;
    layout(location=2) in vec3 iPos;
    layout(location=3) in vec3 iScale;
    layout(location=4) in vec3 iRot;
    layout(location=5) in vec4 iColor;
    uniform mat4 uVP;
    out vec3 vLocalPos;
    out vec3 vWorldPos;
    out vec3 vNormal;
    out vec3 vColor;
    out float vMat;

    mat3 rotEuler(vec3 r) {
      float cx=cos(r.x), sx=sin(r.x), cy=cos(r.y), sy=sin(r.y), cz=cos(r.z), sz=sin(r.z);
      return mat3(cy*cz,cy*sz,-sy, cz*sx*sy-cx*sz,cx*cz+sx*sy*sz,cy*sx, cx*cz*sy+sx*sz,cx*sy*sz-cz*sx,cx*cy);
    }
    void main() {
      mat3 R = rotEuler(iRot);
      vec3 wp = iPos + R * (aPos * iScale);
      vLocalPos = aPos;
      vWorldPos = wp;
      vNormal = normalize(R * aNorm);
      vColor = iColor.rgb;
      vMat = iColor.a;
      gl_Position = uVP * vec4(wp, 1.0);
    }
  `;

  const FS_INST = `#version 300 es
    precision highp float;
    in vec3 vLocalPos;
    in vec3 vWorldPos;
    in vec3 vNormal;
    in vec3 vColor;
    in float vMat;
    uniform vec3 uCamPos;
    uniform vec3 uSunDir;
    uniform float uTime;
    out vec4 fragColor;

    void main() {
      vec3 N = normalize(vNormal);
      vec3 V = normalize(uCamPos - vWorldPos);
      float ndl = max(dot(N, uSunDir), 0.0);
      float fres = pow(1.0 - max(dot(N, V), 0.0), 2.5);
      vec3 H = normalize(uSunDir + V);
      float spec = pow(max(dot(N, H), 0.0), 80.0);

      vec3 col;
      if (vMat < 0.5) {
        // Matte Carbon-Titanium AI Drone chassis
        col = vec3(0.08, 0.11, 0.16) * (0.35 + 0.85 * ndl) + vec3(0.32, 0.72, 1.0) * fres * 0.55 + vec3(0.9) * spec * 0.6;
      } else if (vMat < 1.5) {
        // Enterprise Hardware Code Container: Dark obsidian body + sharp language LED trim!
        vec3 ab = abs(vLocalPos);
        float edge = step(0.41, max(max(ab.x, ab.y), ab.z));
        float band = step(0.36, abs(vLocalPos.y)) * step(abs(vLocalPos.y), 0.43);
        vec3 body = vec3(0.05, 0.07, 0.11) * (0.4 + 0.8 * ndl) + vec3(0.5) * spec * 0.4;
        col = body + vColor * (band * 1.45 + edge * 0.32) + vColor * fres * 0.35;
      } else {
        // Symbolic Animal Hologram / Engine Beacon / Spark (controlled HDR)
        float scan = 0.80 + 0.20 * sin(vWorldPos.y * 16.0 - uTime * 12.0);
        col = vColor * (1.75 + fres * 0.85) * scan;
      }

      float dist = length(uCamPos - vWorldPos);
      float fogF = 1.0 - exp(-dist * dist * 0.000016);
      col = mix(col, vec3(0.05, 0.09, 0.15), clamp(fogF, 0.0, 0.82));
      fragColor = vec4(col, 1.0);
    }
  `;

  // Controlled Cinema Post-Processing (No Overexposed Whiteout!)
  const VS_QUAD = `#version 300 es
    precision highp float;
    const vec2 P[3] = vec2[](vec2(-1.0,-1.0), vec2(3.0,-1.0), vec2(-1.0,3.0));
    out vec2 vUV;
    void main() { vUV = P[gl_VertexID]*0.5+0.5; gl_Position = vec4(P[gl_VertexID], 0.0, 1.0); }
  `;
  const FS_BRIGHT = `#version 300 es
    precision highp float;
    in vec2 vUV;
    uniform sampler2D uSrc;
    out vec4 fragColor;
    void main() {
      vec3 c = texture(uSrc, vUV).rgb;
      float lum = dot(c, vec3(0.2126, 0.7152, 0.0722));
      float soft = smoothstep(1.25, 2.50, lum);
      fragColor = vec4(c * soft, 1.0);
    }
  `;
  const FS_BLUR = `#version 300 es
    precision highp float;
    in vec2 vUV;
    uniform sampler2D uSrc;
    uniform vec2 uDir;
    out vec4 fragColor;
    void main() {
      const float W[5] = float[](0.227027, 0.1945946, 0.1216216, 0.054054, 0.016216);
      vec3 sum = texture(uSrc, vUV).rgb * W[0];
      for (int i = 1; i < 5; i++) {
        vec2 off = uDir * float(i) * 1.4;
        sum += texture(uSrc, vUV + off).rgb * W[i];
        sum += texture(uSrc, vUV - off).rgb * W[i];
      }
      fragColor = vec4(sum, 1.0);
    }
  `;
  const FS_COMPOSITE = `#version 300 es
    precision highp float;
    in vec2 vUV;
    uniform sampler2D uScene;
    uniform sampler2D uBloom1;
    uniform sampler2D uBloom2;
    uniform vec2 uSunScreen; // Screen-space sun position for Volumetric God Rays
    uniform float uSunVis;   // 0..1 visibility when sun is in front of camera
    uniform float uTime;
    uniform float uAlert;
    uniform float uRetro;    // 0.0 = Cinema, 1.0 = 16-Bit Retro
    uniform vec2 uRes;       // Viewport pixel resolution
    out vec4 fragColor;

    vec3 aces(vec3 x) { return clamp((x*(2.51*x+0.03))/(x*(2.43*x+0.59)+0.14), 0.0, 1.0); }
    float hash12(vec2 p) { return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453); }

    // 4x4 Ordered Bayer Matrix (SNES / Genesis 16-bit gradient dithering)
    float bayer4(vec2 p) {
      int x = int(mod(p.x, 4.0));
      int y = int(mod(p.y, 4.0));
      int idx = y * 4 + x;
      const float M[16] = float[16](
         0.0,  8.0,  2.0, 10.0,
        12.0,  4.0, 14.0,  6.0,
         3.0, 11.0,  1.0,  9.0,
        15.0,  7.0, 13.0,  5.0
      );
      return (M[idx] + 0.5) / 16.0 - 0.5;
    }

    void main() {
      // Virtual 16-bit resolution (~270p vertical, square pixels matching viewport aspect)
      float aspect = uRes.x / max(uRes.y, 1.0);
      vec2 grid = aspect >= 1.0 ? vec2(floor(270.0 * aspect + 0.5), 270.0) : vec2(220.0, floor(220.0 / max(aspect, 0.25) + 0.5));
      vec2 sampleUV = uRetro > 0.5 ? (floor(vUV * grid) + 0.5) / grid : vUV;

      // 1. Subtle Optical Edge Chromatic Aberration + Cinema Micro-Contrast Sharpening
      vec2 d = sampleUV - 0.5;
      float r2 = dot(d, d);
      vec2 caOff = d * r2 * (uRetro > 0.5 ? 0.0012 : 0.0038);
      vec3 hdr;
      hdr.r = texture(uScene, sampleUV + caOff).r;
      hdr.g = texture(uScene, sampleUV).g;
      hdr.b = texture(uScene, sampleUV - caOff).b;

      if (uRetro < 0.5) {
        vec2 px = 1.0 / max(uRes, vec2(1.0));
        vec3 blurTap = (
          texture(uScene, sampleUV + vec2( px.x,  0.0)).rgb +
          texture(uScene, sampleUV + vec2(-px.x,  0.0)).rgb +
          texture(uScene, sampleUV + vec2( 0.0,  px.y)).rgb +
          texture(uScene, sampleUV + vec2( 0.0, -px.y)).rgb
        ) * 0.25;
        hdr = max(vec3(0.0), hdr + (hdr - blurTap) * 0.34);
      }

      // 2. Dual-Radius HDR Bloom + Horizontal Anamorphic Lens Streak + 35mm Film Halation
      vec3 b1 = texture(uBloom1, sampleUV).rgb;
      vec3 b2 = texture(uBloom2, sampleUV).rgb;
      vec3 streak = (
        texture(uBloom2, sampleUV + vec2(0.025, 0.0)).rgb +
        texture(uBloom2, sampleUV - vec2(0.025, 0.0)).rgb +
        texture(uBloom2, sampleUV + vec2(0.055, 0.0)).rgb * 0.6 +
        texture(uBloom2, sampleUV - vec2(0.055, 0.0)).rgb * 0.6
      ) * vec3(0.45, 0.72, 1.0) * (uRetro > 0.5 ? 0.12 : 0.18);
      // Kodak Vision3 500T warm crimson-amber halation around intense highlights (Cinema mode)
      vec3 halation = (uRetro < 0.5) ? (b1 * vec3(1.15, 0.36, 0.12) * 0.16) : vec3(0.0);

      // 3. GPU Gems 3 Screen-Space Volumetric God Rays (16-sample radial light scattering)
      vec3 godRays = vec3(0.0);
      if (uSunVis > 0.01) {
        vec2 delta = (sampleUV - uSunScreen) * (0.72 / 16.0);
        vec2 tc = sampleUV - delta * hash12(sampleUV * 512.0 + uTime);
        float illum = 1.0;
        for (int i = 0; i < 16; i++) {
          tc -= delta;
          godRays += texture(uBloom1, clamp(tc, 0.0, 1.0)).rgb * illum;
          illum *= 0.92;
        }
        godRays *= (uSunVis * 0.060) * vec3(1.18, 0.80, 0.48);
      }

      vec3 col = hdr + b1 * 0.24 + b2 * 0.30 + streak + halation + godRays;
      col = aces(col * (uRetro > 0.5 ? 1.16 : 1.12));
      col = pow(col, vec3(1.0 / 2.2));
      col *= clamp(1.0 - r2 * (0.48 + uAlert * 0.24), 0.38, 1.0);

      if (uRetro > 0.5) {
        // 16-Bit Color Pop + 4x4 Ordered Bayer Dithering + RGB555 (24-level) Quantization
        float luma = dot(col, vec3(0.299, 0.587, 0.114));
        col = mix(vec3(luma), col, 1.14);
        vec2 pxCoord = floor(vUV * grid);
        float bayer = bayer4(pxCoord);
        float levels = 24.0;
        col = clamp(floor(col * levels + bayer * 0.85 + 0.5) / levels, 0.0, 1.0);
        float scan = 0.93 + 0.07 * sin(vUV.y * grid.y * 6.2831853);
        col *= scan;
      } else {
        // 4. Cinema Split-Tone Color Grade (deep cool shadows, warm golden highlights) + 35mm Grain
        float lum = dot(col, vec3(0.299, 0.587, 0.114));
        vec3 shadowTint = vec3(0.95, 0.99, 1.05);
        vec3 hiTint     = vec3(1.04, 1.00, 0.94);
        col *= mix(shadowTint, hiTint, smoothstep(0.15, 0.85, lum));
        // Gentle filmic S-curve micro-contrast
        col = mix(col, col * col * (3.0 - 2.0 * col), 0.16);
        float grain = (hash12(gl_FragCoord.xy + fract(uTime) * 100.0) - 0.5) * 0.015;
        col = clamp(col + grain, 0.0, 1.0);
      }
      fragColor = vec4(col, 1.0);
    }
  `;

  const progSky       = createProgram(VS_SKY, FS_SKY);
  const progShadow    = createProgram(VS_SHADOW, FS_SHADOW);
  const progMain      = createProgram(VS_MAIN, FS_MAIN);
  const progOcean     = createProgram(VS_OCEAN, FS_OCEAN);
  const progInst      = createProgram(VS_INST, FS_INST);
  const progBright    = createProgram(VS_QUAD, FS_BRIGHT);
  const progBlur      = createProgram(VS_QUAD, FS_BLUR);
  const progComposite = createProgram(VS_QUAD, FS_COMPOSITE);
  const emptyVAO      = gl.createVertexArray();

  // ============================================================================
  // 6. MONUMENTAL 104m ARK GEOMETRY (Hull-Clipped Decks + Tapered </> + 3-Deck Interior)
  // ============================================================================
  class MeshBuilder {
    constructor() { this.verts = []; }
    pushTri(p0, p1, p2, col, mat, uv0=[0,0], uv1=[1,0], uv2=[1,1]) {
      const n = v3norm(v3cross(v3sub(p1,p0), v3sub(p2,p0)));
      const pts=[p0,p1,p2], uvs=[uv0,uv1,uv2];
      for (let i=0;i<3;i++) this.verts.push(pts[i][0],pts[i][1],pts[i][2], n[0],n[1],n[2], col[0],col[1],col[2], mat, uvs[i][0],uvs[i][1]);
    }
    pushQuad(p0,p1,p2,p3, col, mat, u0=0,v0=0,u1=1,v1=1) {
      this.pushTri(p0,p1,p2,col,mat,[u0,v0],[u1,v0],[u1,v1]);
      this.pushTri(p0,p2,p3,col,mat,[u0,v0],[u1,v1],[u0,v1]);
    }
    addBox(cx,cy,cz, sx,sy,sz, col, mat, ry=0, rz=0, uvScale=0.08) {
      const hx=sx/2, hy=sy/2, hz=sz/2;
      const pts = [[-hx,-hy,-hz],[hx,-hy,-hz],[hx,hy,-hz],[-hx,hy,-hz],[-hx,-hy,hz],[hx,-hy,hz],[hx,hy,hz],[-hx,hy,hz]].map(p => {
        let [x,y,z] = p;
        if (rz) { const c=Math.cos(rz), s=Math.sin(rz); [x,y]=[x*c-y*s, x*s+y*c]; }
        if (ry) { const c=Math.cos(ry), s=Math.sin(ry); [x,z]=[x*c+z*s, -x*s+z*c]; }
        return [x+cx, y+cy, z+cz];
      });
      const faces = [[4,5,6,7,sx,sy],[1,0,3,2,sx,sy],[0,4,7,3,sz,sy],[5,1,2,6,sz,sy],[3,7,6,2,sx,sz],[0,1,5,4,sx,sz]];
      for (const [a,b,c,d,uw,vh] of faces) this.pushQuad(pts[a],pts[b],pts[c],pts[d], col, mat, 0,0, uw*uvScale, vh*uvScale);
    }
    addBeam(a, b, w, h, col, mat, uvScale=0.08) {
      const dir = v3sub(b, a), len = Math.hypot(dir[0],dir[1],dir[2]);
      if (len < 1e-4) return;
      const fwd = v3scale(dir, 1/len);
      const upRef = Math.abs(fwd[1]) > 0.9 ? [1,0,0] : [0,1,0];
      const right = v3norm(v3cross(upRef, fwd)), up = v3cross(fwd, right);
      const hw=w/2, hh=h/2;
      const ring = base => [
        v3add(base, v3add(v3scale(right,-hw), v3scale(up,-hh))),
        v3add(base, v3add(v3scale(right, hw), v3scale(up,-hh))),
        v3add(base, v3add(v3scale(right, hw), v3scale(up, hh))),
        v3add(base, v3add(v3scale(right,-hw), v3scale(up, hh))),
      ];
      const r0=ring(a), r1=ring(b), ul=len*uvScale;
      this.pushQuad(r0[0],r0[1],r1[1],r1[0], col, mat, 0,0, w*uvScale, ul);
      this.pushQuad(r0[1],r0[2],r1[2],r1[1], col, mat, 0,0, h*uvScale, ul);
      this.pushQuad(r0[2],r0[3],r1[3],r1[2], col, mat, 0,0, w*uvScale, ul);
      this.pushQuad(r0[3],r0[0],r1[0],r1[3], col, mat, 0,0, h*uvScale, ul);
      this.pushQuad(r0[3],r0[2],r0[1],r0[0], col, mat, 0,0, w*uvScale, h*uvScale);
      this.pushQuad(r1[0],r1[1],r1[2],r1[3], col, mat, 0,0, w*uvScale, h*uvScale);
    }
    build() {
      const vao = gl.createVertexArray(); gl.bindVertexArray(vao);
      const buf = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buf);
      gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(this.verts), gl.STATIC_DRAW);
      const st = 12 * 4;
      gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 3, gl.FLOAT, false, st, 0);
      gl.enableVertexAttribArray(1); gl.vertexAttribPointer(1, 3, gl.FLOAT, false, st, 12);
      gl.enableVertexAttribArray(2); gl.vertexAttribPointer(2, 3, gl.FLOAT, false, st, 24);
      gl.enableVertexAttribArray(3); gl.vertexAttribPointer(3, 1, gl.FLOAT, false, st, 36);
      gl.enableVertexAttribArray(4); gl.vertexAttribPointer(4, 2, gl.FLOAT, false, st, 40);
      gl.bindVertexArray(null);
      return { vao, count: this.verts.length / 12 };
    }
  }

  const COL_WOOD_TINT  = [1.0, 0.92, 0.85];
  const COL_WOOD_DARK  = [0.55, 0.45, 0.38];
  const COL_BITUMEN    = [0.045, 0.042, 0.052];
  const COL_BRONZE     = [0.92, 0.78, 0.56];
  const COL_GOLD_TOP   = [1.08, 0.92, 0.64];
  const COL_LINEN      = [1.0, 0.97, 0.92];
  const COL_CYAN       = [0.18, 0.76, 1.05];
  const COL_BRASS_GLOW = [1.15, 0.72, 0.26];

  function buildMonumentalArk() {
    const mb = new MeshBuilder();
    const STATIONS = 36;
    const xs = [];
    for (let i = 0; i <= STATIONS; i++) xs.push(lerp(-ARK_HALF_LEN, ARK_HALF_LEN, i / STATIONS));

    const lowerProf = [[-4.2,0.14,1],[-3.5,0.55,1],[-1.8,0.84,1],[0.6,0.97,1],[3.2,1.02,1]];
    const upperProf = [[3.2,1.02,0],[6.8,1.00,0],[10.8,0.97,0],[14.8,0.93,0],[16.8,0.91,0]];

    function loftBand(prof, skipMid) {
      for (let i = 0; i < STATIONS; i++) {
        const x0 = xs[i], x1 = xs[i+1], xm = (x0+x1)*0.5;
        if (skipMid && Math.abs(xm) < 25.5) continue;
        const w0 = hullHalfWidth(x0), w1 = hullHalfWidth(x1);
        const s0 = hullSheerY(x0), s1 = hullSheerY(x1);
        const u0 = (x0 + ARK_HALF_LEN)*0.06, u1 = (x1 + ARK_HALF_LEN)*0.06;

        for (let j = 0; j < prof.length - 1; j++) {
          const [ya, fa, mat] = prof[j], [yb, fb] = prof[j+1];
          const va = (ya + 4.2)*0.10, vb = (yb + 4.2)*0.10;
          const col = mat === 1 ? COL_BITUMEN : COL_WOOD_TINT;
          mb.pushQuad([x0,ya+s0*0.4,w0*fa],[x1,ya+s1*0.4,w1*fa],[x1,yb+s1*0.65,w1*fb],[x0,yb+s0*0.65,w0*fb], col, mat, u0,va,u1,vb);
          mb.pushQuad([x1,ya+s1*0.4,-w1*fa],[x0,ya+s0*0.4,-w0*fa],[x0,yb+s0*0.65,-w0*fb],[x1,yb+s1*0.65,-w1*fb], col, mat, u1,va,u0,vb);
        }
        if (!skipMid) {
          mb.pushQuad([x0,-4.2+s0*0.2,-w0*0.14],[x1,-4.2+s1*0.2,-w1*0.14],[x1,-4.2+s1*0.2,w1*0.14],[x0,-4.2+s0*0.2,w0*0.14], COL_BITUMEN, 1);
        }
      }
    }
    loftBand(lowerProf, false);
    loftBand(upperProf, true);

    // Sturdy Blunt Biblical Bow & Stern End Bulkheads + Clean Solid Bronze Prow Caps (ZERO Z-fighting!)
    mb.addBox(-49.8, 8.2, 0, 1.8, 22.0, 4.4, COL_WOOD_DARK, 0);
    mb.addBox( 49.8, 8.2, 0, 1.8, 22.0, 4.4, COL_WOOD_DARK, 0);
    mb.addBox(0, -4.4, 0, 96.0, 1.4, 3.2, COL_BITUMEN, 1);
    mb.addBox(-50.85, 16.2, 0, 0.75, 7.6, 4.7, COL_GOLD_TOP, 2); // Clean flush Bow Bronze Prow Armor
    mb.addBox( 50.85, 16.2, 0, 0.75, 7.6, 4.7, COL_GOLD_TOP, 2); // Clean flush Stern Bronze Armor

    // Hull-Clipped Deck 1 Floor & Upper Planking (STRICTLY inside hullHalfWidth!)
    for (let i = 0; i < STATIONS; i++) {
      const x0 = xs[i], x1 = xs[i+1], xm = (x0+x1)*0.5;
      const w0 = hullHalfWidth(x0)*0.88, w1 = hullHalfWidth(x1)*0.88;
      mb.pushQuad([x0, 2.2, -w0],[x1, 2.2, -w1],[x1, 2.2, w1],[x0, 2.2, w0], COL_WOOD_DARK, 0, 0,0, 0.5,0.5);

      const uw0 = hullHalfWidth(x0)*0.92, uw1 = hullHalfWidth(x1)*0.92;
      const y0 = 16.8 + hullSheerY(x0)*0.65, y1 = 16.8 + hullSheerY(x1)*0.65;
      if (Math.abs(xm) >= 25.2) {
        mb.pushQuad([x0,y0,-uw0],[x1,y1,-uw1],[x1,y1,uw1],[x0,y0,uw0], COL_WOOD_TINT, 0, 0,0, 1,1);
      } else {
        mb.pushQuad([x0,y0,-uw0],[x1,y1,-uw1],[x1,y1,-9.0],[x0,y0,-9.0], COL_WOOD_TINT, 0, 0,0, 0.6,0.6);
        mb.pushQuad([x0,y0, 9.0],[x1,y1, 9.0],[x1,y1,uw1],[x0,y0,uw0], COL_WOOD_TINT, 0, 0,0, 0.6,0.6);
        // Classic Broad Biblical Ark Clerestory Roof
        mb.pushQuad([x0,19.4,-9.8],[x1,19.4,-9.8],[x1,20.8,0],[x0,20.8,0], COL_WOOD_DARK, 0, 0,0, 0.5,0.5);
        mb.pushQuad([x0,20.8,0],[x1,20.8,0],[x1,19.4,9.8],[x0,19.4,9.8], COL_WOOD_DARK, 0, 0,0, 0.5,0.5);
      }
    }

    // Broad, Sturdy Canonical Gold-Bronze < and > Chevrons (seated flush onto bow/stern upper walls!)
    const bowApex  = [-50.4, 19.2, 0.0], bowBackL = [-25.4, 17.5, -20.8], bowBackR = [-25.4, 17.5, 20.8];
    const stnApex  = [ 50.4, 19.2, 0.0], stnBackL = [ 25.4, 17.5, -20.8], stnBackR = [ 25.4, 17.5, 20.8];
    mb.addBeam(bowApex, bowBackL, 3.6, 1.35, COL_GOLD_TOP, 2);
    mb.addBeam(bowApex, bowBackR, 3.6, 1.35, COL_GOLD_TOP, 2);
    mb.addBeam(stnApex, stnBackL, 3.6, 1.35, COL_GOLD_TOP, 2);
    mb.addBeam(stnApex, stnBackR, 3.6, 1.35, COL_GOLD_TOP, 2);

    // Interlocked Exterior Buttress Ribs & Continuous Cathedral Roof Truss System
    // 1. Continuous Longitudinal Purlins, Ridge Beam & Eave Wall Plates (ties every rib into one unified structure!)
    mb.addBox(0, 20.6,  0.0, 52.4, 1.15, 1.35, COL_WOOD_DARK, 0);   // Central Ridge Beam
    mb.addBox(0, 19.5, -9.5, 52.4, 1.05, 1.15, COL_WOOD_DARK, 0);   // Port Clerestory Purlin
    mb.addBox(0, 19.5,  9.5, 52.4, 1.05, 1.15, COL_WOOD_DARK, 0);   // Starboard Clerestory Purlin
    mb.addBox(0, 16.9, -20.6, 52.4, 1.15, 1.35, COL_WOOD_DARK, 0);  // Port Upper Eave Plate
    mb.addBox(0, 16.9,  20.6, 52.4, 1.15, 1.35, COL_WOOD_DARK, 0);  // Starboard Upper Eave Plate
    mb.addBox(0, 17.55, -20.6, 52.6, 0.36, 1.50, COL_BRONZE, 2);    // Port Bronze Eave Cap
    mb.addBox(0, 17.55,  20.6, 52.6, 0.36, 1.50, COL_BRONZE, 2);    // Starboard Bronze Eave Cap

    // 2. Transverse Cathedral Arches & Bronze Joint Gusset Brackets at every rib station
    for (let x = -24.5; x <= 24.5; x += 7.0) {
      for (let side of [-1, 1]) {
        mb.addBox(x, 10.0, side * 21.0, 1.5, 14.2, 1.75, COL_WOOD_DARK, 0);
        mb.addBox(x, 17.1, side * 21.1, 1.9, 0.95, 2.1, COL_BRONZE, 2);
        mb.addBox(x, 19.5, side * 9.5, 1.5, 1.3, 1.4, COL_BRONZE, 2);
      }
      mb.addBeam([x, 16.9, -20.6], [x, 19.5, -9.5], 1.15, 1.2, COL_WOOD_DARK, 0);
      mb.addBeam([x, 16.9,  20.6], [x, 19.5,  9.5], 1.15, 1.2, COL_WOOD_DARK, 0);
      mb.addBeam([x, 19.5, -9.5],  [x, 20.6,  0.0], 1.15, 1.15, COL_WOOD_DARK, 0);
      mb.addBeam([x, 19.5,  9.5],  [x, 20.6,  0.0], 1.15, 1.15, COL_WOOD_DARK, 0);
      mb.addBeam([x, 19.2, -9.5],  [x, 19.2,  9.5], 0.85, 0.85, COL_WOOD_DARK, 0);
      mb.addBox(x, 20.6, 0.0, 1.5, 1.35, 1.6, COL_BRONZE, 2);
    }

    // Broad 3-Deck Cathedral Galleries + 84 Compartment Bays (x: -24.5 .. +24.5, z: ±15.2)
    const deckYs = [2.2, 6.8, 11.4];
    for (let d = 0; d < 3; d++) {
      const dy = deckYs[d];
      if (d > 0) {
        mb.addBox(0, dy, -14.6, 52.0, 0.55, 11.8, COL_WOOD_TINT, 0);
        mb.addBox(0, dy,  14.6, 52.0, 0.55, 11.8, COL_WOOD_TINT, 0);
        mb.addBox(0, dy + 1.25, -8.8, 50.0, 0.24, 0.24, COL_BRONZE, 2);
        mb.addBox(0, dy + 1.25,  8.8, 50.0, 0.24, 0.24, COL_BRONZE, 2);
        for (let x = -24.5; x <= 24.5; x += 7.0) {
          mb.addBox(x, dy + 0.65, -8.8, 0.24, 1.2, 0.24, COL_BRONZE, 2);
          mb.addBox(x, dy + 0.65,  8.8, 0.24, 1.2, 0.24, COL_BRONZE, 2);
        }
      }
      for (let x = -24.5; x <= 24.5; x += 3.5) {
        mb.addBox(x, dy + 2.1, -15.6, 0.32, 3.8, 6.4, COL_WOOD_DARK, 0);
        mb.addBox(x, dy + 2.1,  15.6, 0.32, 3.8, 6.4, COL_WOOD_DARK, 0);
        if (x < 24.5) {
          mb.addBox(x + 1.75, dy + 0.34, -15.0, 2.2, 0.14, 0.28, COL_CYAN, 4);
          mb.addBox(x + 1.75, dy + 0.34,  15.0, 2.2, 0.14, 0.28, COL_CYAN, 4);
        }
      }
    }

    // 28 Hanging Brass Lanterns — Mounted DIRECTLY to the Clerestory Purlins at z = ±9.5 (ZERO floating chains!)
    for (let x = -24.5; x <= 24.5; x += 7.0) {
      for (let lz of [-9.5, 9.5]) {
        mb.addBox(x, 18.85, lz, 0.55, 0.30, 0.55, COL_BRONZE, 2); // Mounting bracket bolted to purlin underside
        mb.addBeam([x, 18.8, lz], [x, 15.2, lz], 0.12, 0.12, COL_BRONZE, 2);
        mb.addBox(x, 15.0, lz, 0.85, 0.22, 0.85, COL_BRONZE, 2);
        mb.addBox(x, 14.3, lz, 0.60, 1.12, 0.60, COL_BRASS_GLOW, 4);
        mb.addBox(x, 13.6, lz, 0.78, 0.20, 0.78, COL_BRONZE, 2);
      }
    }

    // Low Octagonal Bronze Pedestal for the Dynamic 3D Kinetic arks Architecture Core!
    mb.addBox(0, 2.45, 0, 7.2, 0.55, 7.2, COL_BRONZE, 2, Math.PI * 0.25);
    mb.addBox(0, 2.75, 0, 5.4, 0.24, 5.4, COL_GOLD_TOP, 2, 0);

    // Stock Git Single Gate Frame (Starboard center z=+21.6)
    mb.addBox(0, 6.8, 21.7, 4.6, 5.2, 1.1, COL_WOOD_DARK, 0);
    mb.addBox(0, 9.6, 21.8, 5.8, 0.82, 1.4, COL_BRONZE, 2);

    // Main Mast Seated in Reinforced Roof Partner Cross-Timber & Single Clean Bronze Mast Collar (ZERO Z-fighting!)
    mb.addBox(0, 20.4, 0, 7.2, 1.6, 7.2, COL_WOOD_DARK, 0);
    mb.addBox(0, 21.45, 0, 4.4, 1.05, 4.4, COL_BRONZE, 2);        // Clean solid bronze collar
    mb.addBox(0, 22.05, 0, 3.6, 0.35, 3.6, COL_GOLD_TOP, 2);      // Upper bevel ring
    mb.addBeam([0, 20.4, 0], [0, 50.2, 0], 2.4, 2.4, COL_WOOD_DARK, 0);
    mb.addBox(0, 50.2, 0, 2.85, 0.95, 2.85, COL_BRONZE, 2);       // Bronze Masthead Cap anchoring forestay/backstay!
    mb.addBox(0, 46.8, 0, 5.2, 1.4, 5.2, COL_WOOD_TINT, 0);
    mb.addBox(0, 47.6, 0, 5.6, 0.42, 5.6, COL_BRONZE, 2);

    // Diagonal Yardarms & Woven Linen Sail — Physically Offset +2.2m Forward (+X) of Mast with Bronze Parrel Collars!
    const mastOffX = 2.2;
    const slashTopA = [-6.4 + mastOffX, 45.2,  16.2], slashTopB = [ 6.4 + mastOffX, 45.2, -16.2];
    const slashBotA = [-6.4 + mastOffX, 23.0,  16.2], slashBotB = [ 6.4 + mastOffX, 23.0, -16.2];
    mb.addBeam(slashTopA, [mastOffX, 45.6, 0.0], 2.5, 1.5, COL_GOLD_TOP, 2);
    mb.addBeam([mastOffX, 45.6, 0.0], slashTopB, 2.5, 1.5, COL_GOLD_TOP, 2);
    mb.addBeam(slashBotA, slashBotB, 1.5, 1.2, COL_BRONZE, 2);

    // Physical Bronze Parrel Collars binding the Top Yardarm & Lower Boom to the Mast (zero interpenetration!)
    mb.addBox(0, 45.3, 0, 3.3, 1.3, 3.3, COL_BRONZE, 2);
    mb.addBeam([0.8, 45.3, 0], [mastOffX, 45.5, 0], 1.1, 1.1, COL_GOLD_TOP, 2);
    mb.addBox(0, 23.0, 0, 3.3, 1.1, 3.3, COL_BRONZE, 2);
    mb.addBeam([0.8, 23.0, 0], [mastOffX, 23.0, 0], 0.9, 0.9, COL_GOLD_TOP, 2);

    const segU = 18, segV = 12;
    for (let u = 0; u < segU; u++) {
      for (let v = 0; v < segV; v++) {
        const u0=u/segU, u1=(u+1)/segU, v0=v/segV, v1=(v+1)/segV;
        const pt = (uu, vv) => {
          const p = v3lerp(v3lerp(slashBotA,slashBotB,uu), v3lerp(slashTopA,slashTopB,uu), vv);
          const belly = Math.sin(vv*Math.PI) * Math.sin(uu*Math.PI) * 4.8;
          p[0] += belly * 0.93; p[2] += belly * 0.34;
          return p;
        };
        mb.pushQuad(pt(u0,v0), pt(u1,v0), pt(u1,v1), pt(u0,v1), COL_LINEN, 3, u0, v0, u1, v1);
      }
    }

    // Authentic Non-Clipping Ship Rigging anchored cleanly to Bronze Masthead Cap & Parrel Collar!
    mb.addBeam([0, 50.2, 0], [-49.8, 19.2, 0], 0.34, 0.34, COL_BRONZE, 2);
    mb.addBeam([0, 50.2, 0], [ 49.8, 19.2, 0], 0.34, 0.34, COL_BRONZE, 2);
    for (let sx of [-18.0, -13.5, -9.0]) {
      mb.addBeam([-1.5, 45.6, -1.5], [sx, 17.5, -20.6], 0.22, 0.22, COL_BRONZE, 2);
      mb.addBeam([-1.5, 45.6,  1.5], [sx, 17.5,  20.6], 0.22, 0.22, COL_BRONZE, 2);
    }
    mb.addBeam(slashTopA, [-25.4, 17.5,  20.6], 0.22, 0.22, COL_BRONZE, 2);
    mb.addBeam(slashTopB, [ 25.4, 17.5, -20.6], 0.22, 0.22, COL_BRONZE, 2);
    mb.addBeam(slashBotA, [-16.0, 17.5,  20.6], 0.20, 0.20, COL_BRONZE, 2);
    mb.addBeam(slashBotB, [ 16.0, 17.5, -20.6], 0.20, 0.20, COL_BRONZE, 2);
    return mb.build();
  }

  // Precision-Fitted Bronze Shutters (width 49.0m = exact span between x=-24.5 and x=+24.5 ribs — ZERO overhang!)
  function buildBronzeShutterMesh() {
    const mb = new MeshBuilder();
    mb.addBox(0, 0, 0, 48.8, 4.45, 0.90, COL_WOOD_TINT, 0);
    mb.addBox(0, 0, 0.50, 49.0, 2.0, 0.34, COL_BRONZE, 2);
    mb.addBox(0, 0, 0.68, 48.2, 0.40, 0.14, COL_GOLD_TOP, 2);
    return mb.build();
  }
  function buildParallelRailMesh() {
    const mb = new MeshBuilder();
    mb.addBox(0, 0, 0, 1.3, 0.30, 18.0, COL_BRONZE, 2);
    mb.addBox(0, 0.20, 0, 0.42, 0.14, 18.2, COL_CYAN, 4);
    return mb.build();
  }
  function buildOceanMesh() {
    const verts = [], N = 110, size = 640, step = size / N;
    for (let iz = 0; iz < N; iz++) for (let ix = 0; ix < N; ix++) {
      const x0 = -size/2+ix*step, x1 = x0+step, z0 = -size/2+iz*step, z1 = z0+step;
      verts.push(x0,0,z0, x1,0,z0, x1,0,z1, x0,0,z0, x1,0,z1, x0,0,z1);
    }
    const vao = gl.createVertexArray(); gl.bindVertexArray(vao);
    const buf = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(verts), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 0, 0);
    gl.bindVertexArray(null);
    return { vao, count: verts.length / 3 };
  }
  function createInstancedPool(maxInst) {
    const mb = new MeshBuilder(); mb.addBox(0,0,0, 1,1,1, [1,1,1], 0);
    const raw = [];
    for (let i = 0; i < mb.verts.length; i += 12) raw.push(mb.verts[i],mb.verts[i+1],mb.verts[i+2], mb.verts[i+3],mb.verts[i+4],mb.verts[i+5]);
    const vao = gl.createVertexArray(); gl.bindVertexArray(vao);
    const vbo = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(raw), gl.STATIC_DRAW);
    gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 3, gl.FLOAT, false, 24, 0);
    gl.enableVertexAttribArray(1); gl.vertexAttribPointer(1, 3, gl.FLOAT, false, 24, 12);
    const ibo = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, ibo);
    gl.bufferData(gl.ARRAY_BUFFER, maxInst * 13 * 4, gl.DYNAMIC_DRAW);
    const st = 13 * 4;
    gl.enableVertexAttribArray(2); gl.vertexAttribPointer(2, 3, gl.FLOAT, false, st, 0);  gl.vertexAttribDivisor(2, 1);
    gl.enableVertexAttribArray(3); gl.vertexAttribPointer(3, 3, gl.FLOAT, false, st, 12); gl.vertexAttribDivisor(3, 1);
    gl.enableVertexAttribArray(4); gl.vertexAttribPointer(4, 3, gl.FLOAT, false, st, 24); gl.vertexAttribDivisor(4, 1);
    gl.enableVertexAttribArray(5); gl.vertexAttribPointer(5, 4, gl.FLOAT, false, st, 36); gl.vertexAttribDivisor(5, 1);
    gl.bindVertexArray(null);
    return { vao, ibo, vertCount: raw.length / 6, data: new Float32Array(maxInst * 13), maxInst };
  }

  const meshArk     = buildMonumentalArk();
  const meshShutter = buildBronzeShutterMesh();
  const meshRail    = buildParallelRailMesh();
  const meshOcean   = buildOceanMesh();
  const instPool    = createInstancedPool(3400);

  let instCount = 0;
  function pushInst(px,py,pz, sx,sy,sz, rx,ry,rz, r,g,b, mat) {
    if (instCount >= instPool.maxInst) return;
    const o = instCount * 13, d = instPool.data;
    d[o]=px; d[o+1]=py; d[o+2]=pz; d[o+3]=sx; d[o+4]=sy; d[o+5]=sz;
    d[o+6]=rx; d[o+7]=ry; d[o+8]=rz; d[o+9]=r; d[o+10]=g; d[o+11]=b; d[o+12]=mat;
    instCount++;
  }

  // Ultra-Small Sleek Carbon-Titanium AI Drone (~0.72m vs 104m Monumental Ark!)
  function pushTinyDrone(pos, yaw, sc, carrying, langCol, beaconCol) {
    const [x, y, z] = pos;
    const s = sc * 0.65;
    pushInst(x, y, z, 1.05*s, 0.24*s, 0.72*s, 0, yaw, 0, 0.14, 0.18, 0.24, 0);
    pushInst(x, y + 0.07*s, z, 1.75*s, 0.07*s, 0.12*s, 0, yaw + 0.78, 0, 0.35, 0.42, 0.52, 0);
    pushInst(x, y + 0.07*s, z, 1.75*s, 0.07*s, 0.12*s, 0, yaw - 0.78, 0, 0.35, 0.42, 0.52, 0);
    pushInst(x, y + 0.19*s, z, 0.36*s, 0.12*s, 0.36*s, 0, yaw, 0, beaconCol[0], beaconCol[1], beaconCol[2], 2);
    if (carrying) {
      pushInst(x, y - 0.68*s, z, 1.15*s, 0.66*s, 0.80*s, 0, yaw, 0, langCol[0], langCol[1], langCol[2], 1);
    }
  }

  function pushAnimalHologram(langIdx, bx, by, bz, t, scale) {
    if (scale < 0.05) return;
    const c = LANGS[langIdx].color;
    const bob = Math.sin(t * 4.5 + bx) * 0.20, spin = t * 1.6 + bx * 0.4;
    const y = by + 1.55 + bob, s = scale * 1.4;
    const cs = Math.cos(spin), sn = Math.sin(spin);
    const loc = (lx, ly, lz) => [bx + (lx*cs - lz*sn)*s, y + ly*s, bz + (lx*sn + lz*cs)*s];

    if (langIdx === 0) {
      const p0 = loc(0,0,0), cw = Math.sin(t*9+bx)*0.28, cL = loc(-0.46,0.24,0.28), cR = loc(0.46,0.24,0.28);
      pushInst(p0[0],p0[1],p0[2], 0.68*s,0.28*s,0.46*s, 0,spin,0, c[0],c[1],c[2], 2);
      pushInst(cL[0],cL[1],cL[2], 0.24*s,0.26*s,0.22*s, 0,spin, 0.4+cw, c[0],c[1],c[2], 2);
      pushInst(cR[0],cR[1],cR[2], 0.24*s,0.26*s,0.22*s, 0,spin,-0.4-cw, c[0],c[1],c[2], 2);
    } else if (langIdx === 1) {
      const p0 = loc(0,0.1,0), eL = loc(-0.18,0.46,0), eR = loc(0.18,0.46,0);
      pushInst(p0[0],p0[1],p0[2], 0.44*s,0.62*s,0.40*s, 0,spin,0, c[0],c[1],c[2], 2);
      pushInst(eL[0],eL[1],eL[2], 0.14*s,0.16*s,0.12*s, 0,spin,0, c[0],c[1],c[2], 2);
      pushInst(eR[0],eR[1],eR[2], 0.14*s,0.16*s,0.12*s, 0,spin,0, c[0],c[1],c[2], 2);
    } else if (langIdx === 2) {
      const fl = Math.sin(t*11+bx)*0.42, p0 = loc(0,0.05,0), wL = loc(-0.42,0.12,0), wR = loc(0.42,0.12,0);
      pushInst(p0[0],p0[1],p0[2], 0.26*s,0.22*s,0.65*s, 0,spin,0, c[0],c[1],c[2], 2);
      pushInst(wL[0],wL[1],wL[2], 0.56*s,0.08*s,0.34*s, 0,spin, fl, c[0],c[1],c[2], 2);
      pushInst(wR[0],wR[1],wR[2], 0.56*s,0.08*s,0.34*s, 0,spin,-fl, c[0],c[1],c[2], 2);
    } else if (langIdx === 3) {
      const fl = Math.sin(t*7+bx)*0.35, p0 = loc(0,0,0), nk = loc(0,0.34,0.24), wL = loc(-0.38,0.15,0), wR = loc(0.38,0.15,0);
      pushInst(p0[0],p0[1],p0[2], 0.30*s,0.24*s,0.52*s, 0,spin,0, c[0],c[1],c[2], 2);
      pushInst(nk[0],nk[1],nk[2], 0.12*s,0.42*s,0.12*s, 0.35,spin,0, c[0],c[1],c[2], 2);
      pushInst(wL[0],wL[1],wL[2], 0.48*s,0.07*s,0.36*s, 0,spin, 0.3+fl, c[0],c[1],c[2], 2);
      pushInst(wR[0],wR[1],wR[2], 0.48*s,0.07*s,0.36*s, 0,spin,-0.3-fl, c[0],c[1],c[2], 2);
    } else if (langIdx === 4) {
      const fl = Math.sin(t*13+bx)*0.55, wL = loc(-0.32,0.14,0), wR = loc(0.32,0.14,0);
      pushInst(wL[0],wL[1],wL[2], 0.46*s,0.06*s,0.54*s, 0,spin, 0.4+fl, c[0],c[1],c[2], 2);
      pushInst(wR[0],wR[1],wR[2], 0.46*s,0.06*s,0.54*s, 0,spin,-0.4-fl, c[0],c[1],c[2], 2);
    } else {
      const p0 = loc(0,0.06,0), p1 = loc(0,0.24,0);
      pushInst(p0[0],p0[1],p0[2], 0.50*s,0.34*s,0.58*s, 0.25,spin,0.25, c[0],c[1],c[2], 2);
      pushInst(p1[0],p1[1],p1[2], 0.32*s,0.24*s,0.32*s, 0,spin+0.78,0, 1.0,0.55,0.65, 2);
    }
  }

  // ============================================================================
  // 7. ZERO-CLIPPING HULL-SDF DRONE SWARM (200 TINY DRONES) & 72 INTERIOR BAYS
  // ============================================================================
  const BAYS = [];
  const deckYs = [3.1, 7.7, 12.3];
  for (let d = 0; d < 3; d++) for (let side of [-1, 1]) for (let i = 0; i < 14; i++) {
    BAYS.push({
      x: -22.75 + i * 3.5, y: deckYs[d], z: side * 15.0, side, deck: d,
      lang: (d * 2 + i + (side > 0 ? 1 : 0)) % LANGS.length,
      fillTime: 65.5 + hash1(d * 41 + i * 11 + side * 17) * 14.0,
    });
  }

  function repelFromHullExterior(p) {
    let [x, y, z] = p;
    if (Math.abs(x) < ARK_HALF_LEN + 5.0 && y < 22.5) {
      const safeW = hullHalfWidth(x) + 4.8;
      if (Math.abs(z) < safeW) z = (z >= 0 ? 1 : -1) * safeW;
    }
    if (y > 19.0 && y < 52.0 && Math.abs(x) < 14.0 && Math.abs(z) < 25.0) {
      x = (x >= 0 ? 1 : -1) * 14.5;
    }
    return [x, y, z];
  }

  const DRONES = [];
  for (let i = 0; i < 200; i++) {
    const ang = hash1(i * 1.37) * Math.PI * 2;
    const rad = 78 + hash1(i * 2.91) * 65, alt = 24 + hash1(i * 4.13) * 34;
    const jAng = hash1(i * 9.3) * Math.PI * 2, jRad = 2.6 + Math.pow(hash1(i * 11.7), 0.6) * 15.0;
    DRONES.push({
      id: i, lang: i % LANGS.length,
      startPos: [Math.cos(ang)*rad, alt, Math.sin(ang)*rad],
      orbitRx: 66 + hash1(i*3.17)*24, orbitRz: 36 + hash1(i*6.23)*20, orbitY: 24 + hash1(i*8.41)*18,
      bay: BAYS[i % BAYS.length], phase: hash1(i*7.73), speed: 0.72 + hash1(i*5.11)*0.55,
      jamPos: [Math.cos(jAng)*jRad*1.15, clamp(6.8 + Math.sin(jAng)*jRad*0.55, 2.2, 16.5), 25.2 + hash1(i*13.1)*18.0]
    });
  }

  // ============================================================================
  // 8. 120-SECOND HERO CAMERA CHOREOGRAPHY
  // ============================================================================
  function getDirectorCamera(t) {
    const KF = [
      [0.0,    0.0, 152.0,  0.02,    0.0, 14.0, 0.0,    0, 0, -1, 42],
      [6.5,    0.0, 138.0,  0.02,    0.0, 14.0, 0.0,    0, 0, -1, 42],
      [11.5,   0.0, 120.0,  0.02,    0.0, 14.0, 0.0,    0, 0, -1, 44],

      [15.5,  66.0,  32.0,  58.0,    0.0, 15.0, 0.0,    0, 1,  0, 48],
      [21.0, -72.0,  22.0,  46.0,    0.0, 15.0, 0.0,    0, 1,  0, 50],
      [26.0, -50.0,  34.0, -64.0,    0.0, 15.0, 0.0,    0, 1,  0, 50],

      [33.0,  78.0,  42.0,  66.0,    0.0, 14.0, 0.0,    0, 1,  0, 52],
      [41.5,  38.0,  20.0,  54.0,    0.0,  8.5, 14.0,   0, 1,  0, 48],

      [45.5,  18.0,  13.5,  50.0,    0.0,  7.2, 22.0,   0, 1,  0, 46],
      [54.0, -20.0,  15.5,  48.0,    0.0,  7.2, 22.0,   0, 1,  0, 48],
      [61.5,   2.0,  20.0,  56.0,    0.0,  8.5, 21.0,   0, 1,  0, 50],

      [64.5,  52.0,  22.0,  62.0,    0.0,  9.5,  8.0,   0, 1,  0, 50],
      [70.0, -44.0,  18.0,  56.0,    0.0,  9.5, 10.0,   0, 1,  0, 52],
      [73.8, -28.0,  10.5,  30.0,  -12.0,  9.0,  0.0,   0, 1,  0, 58],

      [77.5, -23.0,   9.6,   2.2,    6.0,  8.2,  0.0,   0, 1,  0, 68],
      [83.0, -14.5,   8.2,  -1.8,   12.0,  7.6,  0.5,   0, 1,  0, 70],
      [88.0,  21.0,  11.8,   2.0,   -8.0,  8.0,  0.0,   0, 1,  0, 68],
      [92.5,  42.0,  20.0,  46.0,    0.0, 10.0,  0.0,   0, 1,  0, 54],
      [96.5,  18.0,   8.8,  -2.2,  -12.0,  7.8,  0.0,   0, 1,  0, 68],
      [100.0,-34.0,  16.0,  36.0,    0.0, 11.0,  0.0,   0, 1,  0, 52],

      [105.5,-74.0,  26.0,  48.0,    6.0, 13.0,  0.0,   0, 1,  0, 48],
      [110.0, 54.0,  48.0,  48.0,    0.0, 13.0,  0.0,   0, 1,  0, 46],

      [115.0,  0.0, 144.0,  0.02,    0.0, 14.0,  0.0,   0, 0, -1, 42],
      [120.0,  0.0, 152.0,  0.02,    0.0, 14.0,  0.0,   0, 0, -1, 42],
    ];
    let idx = 0;
    for (let i = 0; i < KF.length - 1; i++) if (t >= KF[i][0] && t <= KF[i+1][0]) { idx = i; break; }
    if (t >= KF[KF.length - 1][0]) idx = KF.length - 2;
    const a = KF[idx], b = KF[idx+1], u = easeInOutQuart((t - a[0]) / Math.max(0.001, b[0] - a[0]));
    let eye = [lerp(a[1],b[1],u), lerp(a[2],b[2],u), lerp(a[3],b[3],u)];
    let target = [lerp(a[4],b[4],u), lerp(a[5],b[5],u), lerp(a[6],b[6],u)];
    let up = v3norm([lerp(a[7],b[7],u), lerp(a[8],b[8],u), lerp(a[9],b[9],u)]);
    const fov = lerp(a[10], b[10], u);

    const alertI = smoothstep(43.5, 46.0, t) * (1 - smoothstep(60.5, 62.5, t));
    if (alertI > 0.01) {
      eye[0] += Math.sin(t * 47.0) * alertI * 0.45;
      eye[1] += Math.cos(t * 53.0) * alertI * 0.32;
    }
    return { eye, target, up, fov };
  }

  let camMode = 'auto', freeYaw = 0.65, freePitch = 0.28, freeDist = 88;
  let dragging = false, lastMX = 0, lastMY = 0;
  let mouseTargetX = 0, mouseTargetY = 0, mouseCurX = 0, mouseCurY = 0;
  canvas.addEventListener('pointerdown', e => { if (camMode !== 'free') return; dragging = true; lastMX = e.clientX; lastMY = e.clientY; });
  window.addEventListener('pointerup', () => { dragging = false; });
  window.addEventListener('pointermove', e => {
    mouseTargetX = (e.clientX / window.innerWidth - 0.5) * 2.0;
    mouseTargetY = (e.clientY / window.innerHeight - 0.5) * 2.0;
    if (!dragging || camMode !== 'free') return;
    freeYaw -= (e.clientX - lastMX) * 0.007;
    freePitch = clamp(freePitch + (e.clientY - lastMY) * 0.006, -0.25, 1.54);
    lastMX = e.clientX; lastMY = e.clientY;
  });
  canvas.addEventListener('wheel', e => { if (camMode !== 'free') return; e.preventDefault(); freeDist = clamp(freeDist + e.deltaY * 0.08, 16, 200); }, { passive: false });
  let pinchDist0 = 0;
  canvas.addEventListener('touchstart', e => {
    if (camMode === 'free' && e.touches.length === 2) {
      pinchDist0 = Math.hypot(e.touches[0].clientX - e.touches[1].clientX, e.touches[0].clientY - e.touches[1].clientY);
    }
  }, { passive: true });
  canvas.addEventListener('touchmove', e => {
    if (camMode === 'free' && e.touches.length === 2 && pinchDist0 > 0) {
      const d = Math.hypot(e.touches[0].clientX - e.touches[1].clientX, e.touches[0].clientY - e.touches[1].clientY);
      freeDist = clamp(freeDist - (d - pinchDist0) * 0.25, 16, 200);
      pinchDist0 = d;
    }
  }, { passive: true });

  function getActiveCamera(t) {
    if (qaCamOverride) return qaCamOverride;
    if (camMode === 'top') return { eye: [0, 146, 0.02], target: [0, 14, 0], up: [0, 0, -1], fov: 42 };
    if (camMode === 'interior') {
      const sw = Math.sin(t * 0.45) * 16.0;
      return { eye: [sw, 9.2 + Math.cos(t*0.8)*2.5, Math.sin(t*0.4)*2.2], target: [sw + 10, 8.2, 0], up: [0, 1, 0], fov: 68 };
    }
    if (camMode === 'free') {
      return {
        eye: [Math.cos(freePitch)*Math.sin(freeYaw)*freeDist, 12 + Math.sin(freePitch)*freeDist, Math.cos(freePitch)*Math.cos(freeYaw)*freeDist],
        target: [0, 12, 0], up: [0, 1, 0], fov: 48
      };
    }
    const dc = getDirectorCamera(t);
    // Spring-damped subtle mouse parallax (zeroed in exact 90° top-view & QA mode)
    const topBlend = 1.0 - smoothstep(0, 11.5, t) + smoothstep(111.0, 115.0, t);
    const pMask = clamp(1.0 - topBlend, 0, 1) * (qaMode ? 0 : 1);
    mouseCurX = lerp(mouseCurX, mouseTargetX, 0.06);
    mouseCurY = lerp(mouseCurY, mouseTargetY, 0.06);
    dc.eye[0] += mouseCurX * 4.5 * pMask;
    dc.eye[1] -= mouseCurY * 2.5 * pMask;
    return dc;
  }

  // ============================================================================
  // 9. 4-PASS CINEMA RENDERER
  // ============================================================================
  const SUN_DIR = v3norm([0.62, 0.42, 0.66]);
  const uSky   = { invVP: gl.getUniformLocation(progSky,'uInvVP'), cam: gl.getUniformLocation(progSky,'uCamPos'), sun: gl.getUniformLocation(progSky,'uSunDir'), time: gl.getUniformLocation(progSky,'uTime'), alert: gl.getUniformLocation(progSky,'uAlert') };
  const uShad  = { lvp: gl.getUniformLocation(progShadow,'uLightVP'), model: gl.getUniformLocation(progShadow,'uModel'), time: gl.getUniformLocation(progShadow,'uTime') };
  const uMain  = { vp: gl.getUniformLocation(progMain,'uVP'), model: gl.getUniformLocation(progMain,'uModel'), lvp: gl.getUniformLocation(progMain,'uLightVP'), time: gl.getUniformLocation(progMain,'uTime'), cam: gl.getUniformLocation(progMain,'uCamPos'), sun: gl.getUniformLocation(progMain,'uSunDir'), alert: gl.getUniformLocation(progMain,'uAlert'), arks: gl.getUniformLocation(progMain,'uArksPower'), interior: gl.getUniformLocation(progMain,'uInterior'), tWood: gl.getUniformLocation(progMain,'uTexWood'), tSail: gl.getUniformLocation(progMain,'uTexSail'), tBronze: gl.getUniformLocation(progMain,'uTexBronze'), tShad: gl.getUniformLocation(progMain,'uShadowMap') };
  const uOcean = { vp: gl.getUniformLocation(progOcean,'uVP'), time: gl.getUniformLocation(progOcean,'uTime'), speed: gl.getUniformLocation(progOcean,'uSpeed'), cam: gl.getUniformLocation(progOcean,'uCamPos'), sun: gl.getUniformLocation(progOcean,'uSunDir'), alert: gl.getUniformLocation(progOcean,'uAlert'), arks: gl.getUniformLocation(progOcean,'uArksPower') };
  const uInst  = { vp: gl.getUniformLocation(progInst,'uVP'), cam: gl.getUniformLocation(progInst,'uCamPos'), sun: gl.getUniformLocation(progInst,'uSunDir'), time: gl.getUniformLocation(progInst,'uTime') };
  const uBrightSrc = gl.getUniformLocation(progBright,'uSrc');
  const uBlurSrc = gl.getUniformLocation(progBlur,'uSrc'), uBlurDir = gl.getUniformLocation(progBlur,'uDir');
  let retro16 = true;
  const uComp = {
    scene: gl.getUniformLocation(progComposite,'uScene'),
    b1: gl.getUniformLocation(progComposite,'uBloom1'),
    b2: gl.getUniformLocation(progComposite,'uBloom2'),
    sunScreen: gl.getUniformLocation(progComposite,'uSunScreen'),
    sunVis: gl.getUniformLocation(progComposite,'uSunVis'),
    time: gl.getUniformLocation(progComposite,'uTime'),
    alert: gl.getUniformLocation(progComposite,'uAlert'),
    retro: gl.getUniformLocation(progComposite,'uRetro'),
    res: gl.getUniformLocation(progComposite,'uRes'),
  };

  function render3D(t, envT = t) {
    const alert = smoothstep(43.0, 46.5, t) * (1 - smoothstep(61.0, 62.5, t));
    const arksPower = smoothstep(62.2, 66.0, t) * (1.0 - smoothstep(114.5, 119.5, t));
    const shutterOpen = easeOutCubic(clamp((t - 62.6) / 3.4, 0, 1)) * (1 - smoothstep(101.0, 106.0, t));
    const isInterior = smoothstep(73.5, 76.0, t) * (1 - smoothstep(98.5, 101.0, t));
    const voyageBoost = 1.0 + smoothstep(99.0, 103.0, t) * (1.0 - smoothstep(113.0, 118.5, t)) * 1.45;

    const cam = getActiveCamera(t);
    const aspect = W / Math.max(H, 1);
    let effFov = cam.fov;
    if (aspect < 1.15) {
      const baseRad = (cam.fov * Math.PI) / 180;
      const compRad = 2.0 * Math.atan(Math.tan(baseRad * 0.5) * Math.min(1.15 / aspect, 1.85));
      effFov = Math.min(84.0, (compRad * 180.0) / Math.PI);
    }
    const proj = mat4Perspective((effFov * Math.PI) / 180, aspect, 0.5, 740.0);
    const view = mat4LookAt(cam.eye, cam.target, cam.up);
    const vp = mat4Mul(proj, view);
    const invVP = mat4Invert(vp);

    const topBlend = 1.0 - smoothstep(0, 11.5, t) + smoothstep(111.0, 115.0, t);
    const bobMask = clamp(1.0 - topBlend, 0, 1) * (camMode === 'top' ? 0 : 1);
    const arkY = Math.sin(envT * 1.2) * 0.45 * bobMask;
    const arkModel = mat4TRS(0, arkY, 0, Math.sin(envT*0.95)*0.018*bobMask, 0, Math.cos(envT*0.8)*0.012*bobMask, 1, 1, 1);

    const lightPos = v3scale(SUN_DIR, 115);
    const lightVP = mat4Mul(mat4Ortho(-72, 72, -55, 65, 10, 240), mat4LookAt(lightPos, [0, 14, 0], [0, 1, 0]));

    // PASS 1: 2048x2048 Shadow Map
    gl.bindFramebuffer(gl.FRAMEBUFFER, shadowFBO);
    gl.viewport(0, 0, SHADOW_SZ, SHADOW_SZ);
    gl.enable(gl.DEPTH_TEST);
    gl.clear(gl.DEPTH_BUFFER_BIT);
    gl.useProgram(progShadow);
    gl.uniformMatrix4fv(uShad.lvp, false, lightVP);
    gl.uniformMatrix4fv(uShad.model, false, arkModel);
    gl.uniform1f(uShad.time, envT);
    gl.bindVertexArray(meshArk.vao);
    gl.drawArrays(gl.TRIANGLES, 0, meshArk.count);

    // PASS 2: HDR Scene
    gl.bindFramebuffer(gl.FRAMEBUFFER, fboScene.fb);
    gl.viewport(0, 0, W, H);
    gl.clearColor(0.015, 0.025, 0.05, 1.0);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);

    gl.disable(gl.DEPTH_TEST);
    gl.useProgram(progSky);
    gl.uniformMatrix4fv(uSky.invVP, false, invVP);
    gl.uniform3fv(uSky.cam, cam.eye);
    gl.uniform3fv(uSky.sun, SUN_DIR);
    gl.uniform1f(uSky.time, envT);
    gl.uniform1f(uSky.alert, alert);
    gl.bindVertexArray(emptyVAO);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    gl.enable(gl.DEPTH_TEST);

    gl.useProgram(progOcean);
    gl.uniformMatrix4fv(uOcean.vp, false, vp);
    gl.uniform1f(uOcean.time, envT);
    gl.uniform1f(uOcean.speed, voyageBoost);
    gl.uniform3fv(uOcean.cam, cam.eye);
    gl.uniform3fv(uOcean.sun, SUN_DIR);
    gl.uniform1f(uOcean.alert, alert);
    gl.uniform1f(uOcean.arks, arksPower);
    gl.bindVertexArray(meshOcean.vao);
    gl.drawArrays(gl.TRIANGLES, 0, meshOcean.count);

    gl.useProgram(progMain);
    gl.activeTexture(gl.TEXTURE0); gl.bindTexture(gl.TEXTURE_2D, texWood);   gl.uniform1i(uMain.tWood, 0);
    gl.activeTexture(gl.TEXTURE1); gl.bindTexture(gl.TEXTURE_2D, texSail);   gl.uniform1i(uMain.tSail, 1);
    gl.activeTexture(gl.TEXTURE2); gl.bindTexture(gl.TEXTURE_2D, texBronze); gl.uniform1i(uMain.tBronze, 2);
    gl.activeTexture(gl.TEXTURE3); gl.bindTexture(gl.TEXTURE_2D, shadowTex); gl.uniform1i(uMain.tShad, 3);
    gl.uniformMatrix4fv(uMain.vp, false, vp);
    gl.uniformMatrix4fv(uMain.model, false, arkModel);
    gl.uniformMatrix4fv(uMain.lvp, false, lightVP);
    gl.uniform1f(uMain.time, envT);
    gl.uniform3fv(uMain.cam, cam.eye);
    gl.uniform3fv(uMain.sun, SUN_DIR);
    gl.uniform1f(uMain.alert, alert);
    gl.uniform1f(uMain.arks, arksPower);
    gl.uniform1f(uMain.interior, isInterior);
    gl.bindVertexArray(meshArk.vao);
    gl.drawArrays(gl.TRIANGLES, 0, meshArk.count);

    // Shutters retract cleanly into lower (y=3.1) & upper (y=16.5) pockets — ZERO collision with parallel rails!
    gl.bindVertexArray(meshShutter.vao);
    const bandYs = [5.4, 10.0, 14.5];
    const retractYs = [3.1, 3.2, 16.5];
    for (let side of [-1, 1]) for (let b = 0; b < 3; b++) {
      const cy = lerp(bandYs[b], retractYs[b], shutterOpen);
      const sy = lerp(1.0, 0.22, shutterOpen);
      const cz = side * (20.9 + shutterOpen * 0.45);
      const m = mat4Mul(arkModel, mat4TRS(0, cy, cz, 0,0,0, 1, sy, 1));
      gl.uniformMatrix4fv(uMain.model, false, m);
      gl.drawArrays(gl.TRIANGLES, 0, meshShutter.count);
    }

    // 12 Parallel Rails aligned STRICTLY to open bay centers (x = -22.75 + r*7.0, clearing all ribs & dividers!)
    // and seated flush on Deck 2 (y=7.12) & Deck 3 (y=11.72) floor surfaces!
    if (shutterOpen > 0.02) {
      gl.bindVertexArray(meshRail.vao);
      const railXs = [-22.75, -15.75, -8.75, -1.75, 5.25, 12.25];
      for (let side of [-1, 1]) for (let r = 0; r < 6; r++) {
        const ry = (r % 2 === 0) ? 7.12 : 11.72;
        const m = mat4Mul(arkModel, mat4TRS(railXs[r], ry, side*(15.0 + shutterOpen*11.5), 0,0,0, 1,1,shutterOpen));
        gl.uniformMatrix4fv(uMain.model, false, m);
        gl.drawArrays(gl.TRIANGLES, 0, meshRail.count);
      }
    }

    instCount = 0;
    const bayFade = 1.0 - smoothstep(113.5, 118.5, t);
    if (bayFade > 0.005) {
      for (let i = 0; i < BAYS.length; i++) {
        const bay = BAYS[i];
        const stockFilled = (i < 3) && t > (34 + i * 5);
        const arksFilled = t > bay.fillTime;
        if (stockFilled || arksFilled) {
          const pop = (arksFilled ? easeOutCubic(clamp((t - bay.fillTime) / 0.8, 0, 1)) : 1.0) * bayFade;
          const lc = LANGS[bay.lang].color;
          pushInst(bay.x, bay.y + 0.1 + arkY, bay.z, 2.25*pop, 1.38*pop, 2.75*pop, 0,0,0, lc[0],lc[1],lc[2], 1);
          const hGrow = (arksFilled ? easeOutCubic(clamp((t - bay.fillTime - 0.25) / 0.8, 0, 1)) : 0.7) * bayFade;
          pushAnimalHologram(bay.lang, bay.x, bay.y + arkY, bay.side * 11.4, envT, hGrow * 1.18);
        }
      }
    }

    // Dynamic 3D Kinetic arks Architecture Core (Replaces static central pillar!)
    // Visualizes Tier 1 (.git Store), Tier 2 (Lease/Batch-Apply/Ref-Shard + 3D </> & Mobius ∞ Logo), Tier 3 (Shared-Index/CLI/Daemon/Serve)
    {
      const cy = 8.4 + arkY;
      // Gently sway facing along the X-axis cathedral aisle so 3D </> and Mobius ∞ always read crisply!
      const spin = Math.PI * 0.5 + Math.sin(envT * 0.65) * 0.42;
      const cs = Math.cos(spin), sn = Math.sin(spin);
      const rotY = (lx, ly, lz) => [lx * cs - lz * sn, cy + ly, lx * sn + lz * cs];

      // A. Floating 3D Canonical arks Logo: Gold-Bronze </> (aligned cleanly in 3D space)
      const gold = [1.12, 0.86, 0.42];
      // "<" chevron (left)
      const lt1 = rotY(-2.9,  1.65, 0), lt2 = rotY(-2.9,  0.55, 0);
      pushInst(lt1[0], lt1[1], lt1[2], 2.2, 0.36, 0.36, 0, spin,  0.56, gold[0], gold[1], gold[2], 2);
      pushInst(lt2[0], lt2[1], lt2[2], 2.2, 0.36, 0.36, 0, spin, -0.56, gold[0], gold[1], gold[2], 2);
      // ">" chevron (right)
      const gt1 = rotY( 2.9,  1.65, 0), gt2 = rotY( 2.9,  0.55, 0);
      pushInst(gt1[0], gt1[1], gt1[2], 2.2, 0.36, 0.36, 0, spin, -0.56, gold[0], gold[1], gold[2], 2);
      pushInst(gt2[0], gt2[1], gt2[2], 2.2, 0.36, 0.36, 0, spin,  0.56, gold[0], gold[1], gold[2], 2);
      // "/" center slash
      const sl0 = rotY(0.0, 1.1, 0);
      pushInst(sl0[0], sl0[1], sl0[2], 0.42, 3.3, 0.38, 0, spin, -0.34, gold[0], gold[1], gold[2], 2);

      // B. 3D Luminous Cyan Mobius Infinity Loop (∞) beneath </> — 28 animated lemniscate segments!
      for (let m = 0; m < 28; m++) {
        const a = (m / 28) * Math.PI * 2;
        const denom = 1.0 + Math.sin(a) * Math.sin(a);
        const mx = (3.4 * Math.cos(a)) / denom;
        const my = -1.65 + (1.45 * Math.sin(a) * Math.cos(a)) / denom;
        const mz = 0.55 * Math.sin(a); // True 3D over/under Mobius twist!
        const mp = rotY(mx, my, mz);
        const pulse = 0.75 + 0.35 * Math.sin(a * 2.0 - envT * 6.0);
        pushInst(mp[0], mp[1], mp[2], 0.52, 0.34, 0.34, 0, spin + a, 0.3, 0.16 * pulse, 0.82 * pulse, 1.25 * pulse, 2);
      }

      // C. Tier 1 (Deck 1, y=3.7): .git Filesystem Object Store Ring (16 segments + 8 pack/object nodes)
      const r1 = 5.4, y1 = 3.7 + arkY;
      for (let k = 0; k < 16; k++) {
        const ang = (k / 16) * Math.PI * 2 + envT * 0.35;
        pushInst(Math.cos(ang)*r1, y1, Math.sin(ang)*r1, 1.75, 0.22, 0.34, 0, -ang + Math.PI*0.5, 0, 0.88, 0.66, 0.32, 0);
        if (k % 2 === 0) {
          pushInst(Math.cos(ang)*r1, y1 + 0.42, Math.sin(ang)*r1, 0.45, 0.45, 0.45, 0.4, ang, 0.4, 1.05, 0.78, 0.34, 2);
        }
      }

      // D. Tier 2 (Deck 2, y=8.2): Counter-Rotating Lease · Batch-Apply · Ref-Shard Gyro Rings
      const r2 = 6.2;
      for (let k = 0; k < 20; k++) {
        const ang = (k / 20) * Math.PI * 2 - envT * 0.85;
        const gx = Math.cos(ang) * r2;
        const gy = cy + Math.sin(ang) * 1.1;
        const gz = Math.sin(ang) * r2;
        pushInst(gx, gy, gz, 1.35, 0.16, 0.22, 0.18, -ang + Math.PI*0.5, 0, 0.14, 0.78, 1.15, 2);
      }

      // E. Tier 3 (Deck 3, y=12.8): Shared-Index & 3 Symmetry Pillars (git CLI · arks daemon · arks serve/gh)
      const r3 = 5.0, y3 = 12.8 + arkY;
      for (let k = 0; k < 14; k++) {
        const ang = (k / 14) * Math.PI * 2 + envT * 0.55;
        pushInst(Math.cos(ang)*r3, y3, Math.sin(ang)*r3, 1.55, 0.18, 0.26, 0, -ang + Math.PI*0.5, 0, 0.24, 0.62, 1.0, 2);
      }
      // 3 Bright Orbital Pillar Nodes (CLI, Daemon, Serve/Hub)
      const pillarCols = [[1.0, 0.78, 0.32], [0.16, 0.86, 1.18], [0.95, 0.38, 0.22]];
      for (let p = 0; p < 3; p++) {
        const ang = (p / 3) * Math.PI * 2 + envT * 1.15;
        const pc = pillarCols[p];
        pushInst(Math.cos(ang)*5.8, y3 + 0.65, Math.sin(ang)*5.8, 0.82, 0.82, 0.82, envT*1.5, ang, envT, pc[0], pc[1], pc[2], 2);
      }

      // F. Live Optical Data Packets streaming from both 3-deck bay walls into the Kinetic Core!
      if (arksPower > 0.1) {
        for (let s = 0; s < 24; s++) {
          const prog = fract(envT * 0.85 + hash1(s * 5.7));
          const side = s % 2 === 0 ? 1 : -1;
          const bx = -18.0 + (s % 6) * 7.2;
          const by = deckYs[s % 3] + 0.8 + arkY;
          const px = lerp(bx, 0, prog);
          const py = lerp(by, cy, prog);
          const pz = lerp(side * 12.5, side * 3.8, prog);
          const lc = LANGS[s % LANGS.length].color;
          pushInst(px, py, pz, 0.26, 0.26, 1.35, 0, Math.atan2(-bx, -side*8.7), 0, lc[0]*1.2, lc[1]*1.2, lc[2]*1.2, 2);
        }
      }
    }

    const swarmVis = smoothstep(24.0, 28.0, t) * (1 - smoothstep(111.5, 114.5, t));
    if (swarmVis > 0.01) {
      for (let i = 0; i < DRONES.length; i++) {
        const dr = DRONES[i], lc = LANGS[dr.lang].color;
        const beaconCol = alert > 0.3 ? [1.2, 0.12, 0.16] : [0.22, 0.85, 1.2];
        let pos, yaw = 0, carrying = true;
        if (t < 42.5) {
          const approach = easeOutCubic(clamp(clamp((t-24)/18.5,0,1)*1.15 - dr.phase*0.22, 0, 1));
          const ang = t*0.42*dr.speed + dr.id*0.53;
          pos = repelFromHullExterior(v3lerp(dr.startPos, [Math.cos(ang)*dr.orbitRx, dr.orbitY+Math.sin(t*1.1+dr.id)*4.5, Math.sin(ang)*dr.orbitRz], approach));
          yaw = Math.atan2(-pos[0], -pos[2]);
        } else if (t < 62.5) {
          const jamT = easeOutCubic(clamp((t - 42.5) / 4.2, 0, 1));
          const ang0 = 42.5*0.42*dr.speed + dr.id*0.53;
          const prevPos = repelFromHullExterior([Math.cos(ang0)*dr.orbitRx, dr.orbitY, Math.sin(ang0)*dr.orbitRz]);
          const tJam = [dr.jamPos[0]+Math.sin(t*13+dr.id)*0.4, dr.jamPos[1]+Math.cos(t*15+dr.id)*0.35, Math.max(25.2, dr.jamPos[2]+Math.sin(t*11+dr.id)*0.4)];
          pos = repelFromHullExterior(v3lerp(prevPos, tJam, jamT));
          yaw = Math.atan2(-pos[0], 21.5 - pos[2]);
        } else if (t < 101.0) {
          const cyc = fract((t - 62.5)*0.19*dr.speed + dr.phase), bay = dr.bay;
          const pO = [bay.x, bay.y+1.4, bay.side*50], pP = [bay.x, bay.y+1.0, bay.side*26.5];
          const pD = [bay.x, bay.y+1.0, bay.z], pE1 = [bay.x, bay.y+2.4, bay.side*26.5], pE2 = [bay.x+bay.side*14, 26+(dr.id%7)*2, bay.side*54];
          if (cyc < 0.28) { pos = v3lerp(pO,pP,cyc/0.28); carrying = true; }
          else if (cyc < 0.52) { pos = v3lerp(pP,pD,(cyc-0.28)/0.24); carrying = true; }
          else if (cyc < 0.72) { pos = v3lerp(pD,pE1,(cyc-0.52)/0.20); carrying = false; }
          else { pos = v3lerp(pE1,pE2,(cyc-0.72)/0.28); carrying = false; }
          yaw = bay.side > 0 ? Math.PI : 0;
        } else {
          const ang = t*0.55*dr.speed + dr.id*0.45;
          pos = repelFromHullExterior([Math.cos(ang)*(68+(dr.id%8)*3), 24+Math.sin(t*1.6+dr.id)*6, Math.sin(ang)*(38+(dr.id%6)*2.8)]);
          yaw = ang + Math.PI*0.5; carrying = (dr.id % 3 === 0);
        }
        pushTinyDrone(pos, yaw, swarmVis, carrying, lc, beaconCol);
      }
    }

    if (alert > 0.05) {
      const pulse = 0.85 + 0.25 * Math.sin(t * 16.0);
      pushInst(0, 6.8 + arkY, 22.8, 6.2*pulse, 0.45, 0.45, 0,0, 0.72, 1.35,0.08,0.14, 2);
      pushInst(0, 6.8 + arkY, 22.8, 6.2*pulse, 0.45, 0.45, 0,0,-0.72, 1.35,0.08,0.14, 2);
      for (let s = 0; s < 42; s++) {
        const life = fract(t * 2.4 + hash1(s * 3.1));
        const sz = (1 - life) * 0.28;
        pushInst((hash1(s*7.1)-0.5)*16*life, 6.8+(4+hash1(s*9.7)*10)*life-10*life*life, 23.2+(4+hash1(s*5.3)*11)*life, sz,sz,sz*2.5, 0,0,0, 1.4,0.35,0.12, 2);
      }
    }

    for (let s = 0; s < 32; s++) {
      const life = fract(envT * 1.35 * voyageBoost + hash1(s * 4.7));
      const side = s % 2 === 0 ? 1 : -1, szp = (1 - life) * 0.65;
      pushInst(-51.5 + life*15, -0.5 + Math.sin(life*Math.PI)*(3.2+voyageBoost*2.2), side*(1.2+life*10+hash1(s*8.3)*2.8), szp,szp,szp, 0,0,0, 0.65,0.82,0.95, 2);
    }

    if (instCount > 0) {
      gl.useProgram(progInst);
      gl.uniformMatrix4fv(uInst.vp, false, vp);
      gl.uniform3fv(uInst.cam, cam.eye);
      gl.uniform3fv(uInst.sun, SUN_DIR);
      gl.uniform1f(uInst.time, envT);
      gl.bindVertexArray(instPool.vao);
      gl.bindBuffer(gl.ARRAY_BUFFER, instPool.ibo);
      gl.bufferSubData(gl.ARRAY_BUFFER, 0, instPool.data.subarray(0, instCount * 13));
      gl.drawArraysInstanced(gl.TRIANGLES, 0, instPool.vertCount, instCount);
    }

    // PASS 3: Dual-Radius Controlled HDR Bloom
    gl.disable(gl.DEPTH_TEST);
    gl.bindVertexArray(emptyVAO);
    gl.bindFramebuffer(gl.FRAMEBUFFER, fboB1A.fb);
    gl.viewport(0, 0, fboB1A.w, fboB1A.h);
    gl.useProgram(progBright);
    gl.activeTexture(gl.TEXTURE0); gl.bindTexture(gl.TEXTURE_2D, fboScene.tex); gl.uniform1i(uBrightSrc, 0);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    gl.useProgram(progBlur);
    gl.bindFramebuffer(gl.FRAMEBUFFER, fboB1B.fb);
    gl.bindTexture(gl.TEXTURE_2D, fboB1A.tex); gl.uniform1i(uBlurSrc, 0); gl.uniform2f(uBlurDir, 1/fboB1A.w, 0);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    gl.bindFramebuffer(gl.FRAMEBUFFER, fboB1A.fb);
    gl.bindTexture(gl.TEXTURE_2D, fboB1B.tex); gl.uniform2f(uBlurDir, 0, 1/fboB1A.h);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    gl.bindFramebuffer(gl.FRAMEBUFFER, fboB2A.fb);
    gl.viewport(0, 0, fboB2A.w, fboB2A.h);
    gl.bindTexture(gl.TEXTURE_2D, fboB1A.tex); gl.uniform2f(uBlurDir, 1.2/fboB2A.w, 0);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    gl.bindFramebuffer(gl.FRAMEBUFFER, fboB2B.fb);
    gl.bindTexture(gl.TEXTURE_2D, fboB2A.tex); gl.uniform2f(uBlurDir, 0, 1.2/fboB2A.h);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    // PASS 4: ACES Filmic Composite + Volumetric God Rays + Anamorphic Streak + CA + Film Grain
    const sunWorld = v3add(cam.eye, v3scale(SUN_DIR, 200.0));
    const sx = vp[0]*sunWorld[0] + vp[4]*sunWorld[1] + vp[8]*sunWorld[2] + vp[12];
    const sy = vp[1]*sunWorld[0] + vp[5]*sunWorld[1] + vp[9]*sunWorld[2] + vp[13];
    const sw = vp[3]*sunWorld[0] + vp[7]*sunWorld[1] + vp[11]*sunWorld[2] + vp[15];
    const camFwd = v3norm(v3sub(cam.target, cam.eye));
    const sunVis = sw > 0.1 ? clamp(v3dot(camFwd, SUN_DIR) * 1.4, 0, 1) * (1 - isInterior * 0.7) : 0.0;
    const sunUVx = sw > 0.1 ? (sx / sw) * 0.5 + 0.5 : 0.5;
    const sunUVy = sw > 0.1 ? (sy / sw) * 0.5 + 0.5 : 0.5;

    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, W, H);
    gl.useProgram(progComposite);
    gl.activeTexture(gl.TEXTURE0); gl.bindTexture(gl.TEXTURE_2D, fboScene.tex); gl.uniform1i(uComp.scene, 0);
    gl.activeTexture(gl.TEXTURE1); gl.bindTexture(gl.TEXTURE_2D, fboB1A.tex);   gl.uniform1i(uComp.b1, 1);
    gl.activeTexture(gl.TEXTURE2); gl.bindTexture(gl.TEXTURE_2D, fboB2B.tex);   gl.uniform1i(uComp.b2, 2);
    gl.uniform2f(uComp.sunScreen, sunUVx, sunUVy);
    gl.uniform1f(uComp.sunVis, sunVis);
    gl.uniform1f(uComp.time, envT);
    gl.uniform1f(uComp.alert, alert);
    gl.uniform1f(uComp.retro, retro16 ? 1.0 : 0.0);
    gl.uniform2f(uComp.res, W, H);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  // ============================================================================
  // 10. DOM HERO UI SYNC, AUDIO & FLOATING DIRECTOR CONTROLS
  // ============================================================================
  const elTop = document.getElementById('arks-telemetry-top');
  const elSub = document.getElementById('arks-telemetry-sub');
  const elDot = document.getElementById('arks-status-dot');
  const elTitle = document.getElementById('arks-hero-title');
  const elDesc = document.getElementById('arks-hero-desc');
  const elLockToast = document.getElementById('arks-lock-toast');
  const elAliasFlash = document.getElementById('arks-alias-flash');
  const elArchStack = document.getElementById('arks-arch-stack');
  const elTime = document.getElementById('arks-time-readout');
  const elFill = document.getElementById('arks-timeline-fill');
  const elRail = document.getElementById('arks-timeline-rail');
  const elTimeline = document.getElementById('arks-timeline');
  const btnPlay = document.getElementById('arks-btn-play');
  const btnAudio = document.getElementById('arks-btn-audio');
  const btnRecord = document.getElementById('arks-btn-record');

  let lastChapterId = '';
  function getChapter(t) { for (const c of CHAPTERS) if (t >= c.t && t < c.end) return c; return CHAPTERS[CHAPTERS.length - 1]; }

  function syncHeroUI(t) {
    const ch = getChapter(t);
    const alert = t >= 43.5 && t < 61.8;
    const flash = t >= 62.1 && t < 65.2;
    const showArch = t >= 74.5 && t < 99.5;

    const chKey = ch.id;
    if (chKey !== lastChapterId) {
      lastChapterId = chKey;
      const chIdx = CHAPTERS.indexOf(ch);
      const locCh = COPY_EN.chapters[chIdx] || ch;
      elTop.textContent = `${ch.id} · ${locCh.name}`;
      elSub.textContent = locCh.sub;
      elTitle.innerHTML = locCh.title;
      elDesc.innerHTML = locCh.desc;
      elDot.classList.toggle('is-lock', alert);
    }

    elLockToast.style.opacity = alert ? '1' : '0';
    elLockToast.style.visibility = alert ? 'visible' : 'hidden';
    elAliasFlash.style.opacity = flash ? '1' : '0';
    elAliasFlash.style.visibility = flash ? 'visible' : 'hidden';
    elArchStack.style.opacity = showArch ? '1' : '0';
    elArchStack.style.visibility = showArch ? 'visible' : 'hidden';

    const ct = Math.max(0, Math.min(DURATION, Number.isFinite(t) ? t : 0));
    const m = Math.floor(ct / 60), s = Math.floor(ct % 60);
    elTime.textContent = `${String(m).padStart(2,'0')}:${String(s).padStart(2,'0')}`;
    elFill.style.width = `${(ct / DURATION) * 100}%`;
    syncSubtitles(ct);
  }

  // ============================================================================
  // 11. STUDIO NEURAL VOICEOVER (Web Audio AudioBuffer) + CINEMA SUBTITLES + PROCEDURAL BGM
  // ============================================================================
  // 16 studio-quality neural English voiceover clips (en-US-AndrewNeural) embedded as base64 MP3s,
  // decoded via Web Audio API so they work 100% identically on every OS/browser AND record into WebM!
  // Narration MP3 clips are lazy-fetched on demand from data-audio-base (0 KB initial payload)

  const NARRATION_CUES = [
    { t:   0.4, end:   6.1, tag: 'CH.01 · PROLOGUE',     sub: 'In the age of AI agents, one repository becomes an ocean.' },
    { t:   6.3, end:  11.4, tag: 'CH.01 · ARKS',         sub: 'Meet <span class="text-sky-300 font-semibold">arks</span>, built for multi-session kinetic scale.' },
    { t:  11.8, end:  17.7, tag: 'CH.02 · NATIVE RUST',  sub: 'Native Rust. Zero wrapper. Never spawns stock <code class="mono text-sky-300">git</code> or <code class="mono text-sky-300">gh</code>.' },
    { t:  17.9, end:  25.9, tag: 'CH.02 · SAME .GIT',    sub: 'Same <code class="mono text-amber-200">.git</code> on disk. Objects, packs, refs &amp; signing intact.' },
    { t:  26.8, end:  34.4, tag: 'CH.03 · THE SWARM',    sub: '200 AI agents converge: Rust, Go, JS, HTML, CSS &amp; Ruby.' },
    { t:  35.4, end:  40.6, tag: 'CH.03 · CONTENTION',   sub: 'Every session commits, branches, and ships simultaneously.' },
    { t:  43.8, end:  50.1, tag: 'CH.04 · BOTTLENECK',   sub: 'Stock Git chokes on a single <code class="mono text-rose-300">.git/index.lock</code> bottleneck.' },
    { t:  52.5, end:  57.7, tag: 'CH.04 · STALL',        sub: 'Retries cascade. Worktrees stall. The swarm grinds to a halt.' },
    { t:  62.2, end:  65.9, tag: 'CH.05 · DROP-IN',      sub: '<code class="mono text-sky-300 font-bold">$ alias git=arks</code>. One line changes everything.' },
    { t:  67.0, end:  72.7, tag: 'CH.05 · 12 RAILS',     sub: '<span class="text-amber-200 font-semibold">12 parallel rails</span> unlock across 3 decks simultaneously.' },
    { t:  75.0, end:  80.1, tag: 'CH.06 · KINETIC CORE', sub: 'Inside the Kinetic Engine: 3 interlocking tiers.' },
    { t:  82.8, end:  88.7, tag: 'CH.06 · ARCHITECTURE', sub: 'Product leases · Batch-apply · Ref-sharding · Shared-index.' },
    { t:  91.5, end:  96.4, tag: 'CH.06 · INTERCHANGE',  sub: 'Zero lock thrash. Zero corruption. Pure Git interchange.' },
    { t:  99.8, end: 106.8, tag: 'CH.07 · ONE BINARY',   sub: 'One binary: <code class="mono text-sky-300">git</code> · <code class="mono text-sky-300">gh</code> · <code class="mono text-sky-300">arks daemon</code> · <code class="mono text-sky-300">arks serve</code>.' },
    { t: 107.0, end: 111.8, tag: 'CH.07 · VERIFIED',     sub: 'Clean-room verified. Built for autonomous velocity.' },
    { t: 112.6, end: 117.3, tag: 'CH.08 · SAIL WITH ARKS', sub: 'Adopt in one line. Preserve every revision. <span class="text-amber-200 font-semibold">arks.</span>' },
  ];

  let subtitlesEnabled = true, voiceEnabled = false;
  let lastCueIdx = -1, isNarrationSpeaking = false, activeSpokenCueIdx = -1;
  const studioBuffers = new Array(NARRATION_CUES.length).fill(null);
  const studioDecoding = new Array(NARRATION_CUES.length).fill(null);
  let activeVoiceSrc = null, voiceGain = null;

  const elSubBox = document.getElementById('arks-subtitle-box');
  const elSubTag = document.getElementById('arks-sub-tag');
  const elSubIdx = document.getElementById('arks-sub-cue-idx');
  const elSubText = document.getElementById('arks-sub-text');
  const elSubBar = document.getElementById('arks-sub-bar');
  const elSubEq = document.getElementById('arks-sub-eq');
  const btnCC = document.getElementById('arks-btn-cc');
  const btnVoice = document.getElementById('arks-btn-voice');

  function decodeStudioCue(idx) {
    if (studioBuffers[idx]) return Promise.resolve(studioBuffers[idx]);
    if (studioDecoding[idx]) return studioDecoding[idx];
    if (!audioCtx) return Promise.resolve(null);
    const clipUrl = `${audioBase}/cue_${String(idx).padStart(2, '0')}.mp3`;
    studioDecoding[idx] = fetch(clipUrl)
      .then(res => (res.ok ? res.arrayBuffer() : null))
      .then(arr => (arr ? audioCtx.decodeAudioData(arr) : null))
      .then(buf => { studioBuffers[idx] = buf; return buf; })
      .catch(() => null);
    return studioDecoding[idx];
  }

  function stopStudioVoice() {
    if (activeVoiceSrc) {
      try { activeVoiceSrc.onended = null; activeVoiceSrc.stop(); } catch (_) {}
      try { activeVoiceSrc.disconnect(); } catch (_) {}
      activeVoiceSrc = null;
    }
    isNarrationSpeaking = false;
    activeSpokenCueIdx = -1;
  }

  btnCC.addEventListener('click', () => {
    subtitlesEnabled = !subtitlesEnabled;
    btnCC.classList.toggle('active', subtitlesEnabled);
    syncSubtitles(simTime);
  });

  btnVoice.addEventListener('click', () => {
    const soundCta = document.getElementById('arks-sound-cta');
    if (soundCta) soundCta.classList.add('arks-hidden');
    voiceEnabled = !voiceEnabled;
    btnVoice.classList.toggle('active', voiceEnabled);
    if (!voiceEnabled) {
      stopStudioVoice();
    } else {
      initCinemaAudio();
      lastCueIdx = -1;
      stopStudioVoice();
      // Pre-warm first couple clips and play current/nearest cue immediately
      syncNarration(simTime, true);
    }
  });

  function findActiveCue(t) {
    for (let i = 0; i < NARRATION_CUES.length; i++) {
      const c = NARRATION_CUES[i];
      if (t >= c.t && t <= c.end) return i;
    }
    return -1;
  }

  function findNearestCue(t) {
    const active = findActiveCue(t);
    if (active !== -1) return active;
    for (let i = 0; i < NARRATION_CUES.length; i++) {
      if (NARRATION_CUES[i].t >= t) return i;
    }
    return 0;
  }

  function syncSubtitles(t) {
    if (!subtitlesEnabled) {
      elSubBox.style.opacity = '0';
      elSubBox.style.transform = 'translateY(6px)';
      return;
    }
    const idx = (voiceEnabled && isNarrationSpeaking && activeSpokenCueIdx >= 0) ? activeSpokenCueIdx : findActiveCue(t);
    if (idx === -1) {
      elSubBox.style.opacity = '0';
      elSubBox.style.transform = 'translateY(6px)';
      return;
    }
    const c = NARRATION_CUES[idx];
    const locCue = COPY_EN.cues[idx] || c;
    const pct = clamp((t - c.t) / Math.max(0.1, c.end - c.t), 0, 1);
    elSubTag.textContent = locCue.tag;
    elSubIdx.textContent = `${String(idx + 1).padStart(2, '0')}/${NARRATION_CUES.length}`;
    const cueKey = `en:${idx}`;
    if (elSubText.dataset.cue !== cueKey) {
      elSubText.dataset.cue = cueKey;
      elSubText.innerHTML = locCue.sub;
    }
    elSubBar.style.width = `${(pct * 100).toFixed(1)}%`;
    elSubEq.style.opacity = isNarrationSpeaking ? '1' : '0.4';
    elSubBox.style.opacity = '1';
    elSubBox.style.transform = 'translateY(0px)';
  }

  function syncNarration(t, fromUserClick = false) {
    if (!voiceEnabled || !playing) return;
    if (!audioCtx) initCinemaAudio();
    if (!fromUserClick && isNarrationSpeaking) return;
    const idx = fromUserClick ? findNearestCue(t) : findActiveCue(t);
    if (idx === -1 || (!fromUserClick && idx === lastCueIdx)) return;

    lastCueIdx = idx;
    activeSpokenCueIdx = idx;
    isNarrationSpeaking = true;
    // Pre-decode next cue in background for zero-latency playback
    if (idx + 1 < NARRATION_CUES.length) decodeStudioCue(idx + 1);

    decodeStudioCue(idx).then(buf => {
      if (!buf || !voiceEnabled || !playing || activeSpokenCueIdx !== idx) {
        if (activeSpokenCueIdx === idx) { isNarrationSpeaking = false; activeSpokenCueIdx = -1; }
        return;
      }
      if (activeVoiceSrc) {
        try { activeVoiceSrc.onended = null; activeVoiceSrc.stop(); } catch (_) {}
      }
      const src = audioCtx.createBufferSource();
      src.buffer = buf;
      const rate = 1.03;
      src.playbackRate.value = rate;
      src.connect(voiceGain || audioCtx.destination);
      activeVoiceSrc = src;
      const realDur = buf.duration / rate;
      NARRATION_CUES[idx].end = Math.max(NARRATION_CUES[idx].end, NARRATION_CUES[idx].t + realDur + 0.1);
      src.onended = () => {
        if (activeVoiceSrc === src) activeVoiceSrc = null;
        if (activeSpokenCueIdx === idx) { isNarrationSpeaking = false; activeSpokenCueIdx = -1; }
      };
      src.start(0);
    });
  }

  function getNarrationTimeScale(t) {
    if (!voiceEnabled || !isNarrationSpeaking || activeSpokenCueIdx < 0) return 1.0;
    const cue = NARRATION_CUES[activeSpokenCueIdx];
    if (!cue) return 1.0;
    if (t >= cue.end - 0.08) return 0.0;
    if (t >= cue.end - 0.55) return 0.35;
    return 1.0;
  }

  let audioCtx = null, audioEnabled = false;
  let masterGain = null, wetGain = null, dacFilter = null, recDest = null;
  let oceanFilter = null, oceanGain = null, swarmGain = null, swarmFilter = null, swarmOsc1 = null, swarmOsc2 = null;
  let nextStepTime = 0, stepIndex = 0, lastPadChord = -1, aliasDropped = false, lastSparkTime = 0;

  function createNoiseBuffer(ctx, secs, pink = true) {
    const len = Math.floor(ctx.sampleRate * secs);
    const buf = ctx.createBuffer(2, len, ctx.sampleRate);
    for (let ch = 0; ch < 2; ch++) {
      const d = buf.getChannelData(ch);
      let b0=0, b1=0, b2=0, b3=0, b4=0, b5=0, b6=0;
      for (let i = 0; i < len; i++) {
        const w = Math.random() * 2 - 1;
        if (pink) {
          b0 = 0.99886*b0 + w*0.0555179; b1 = 0.99332*b1 + w*0.0750759;
          b2 = 0.96900*b2 + w*0.1538520; b3 = 0.86650*b3 + w*0.3104856;
          b4 = 0.55000*b4 + w*0.5329522; b5 = -0.7616*b5 - w*0.0168980;
          d[i] = (b0 + b1 + b2 + b3 + b4 + b5 + b6 + w*0.5362) * 0.04;
          b6 = w * 0.115926;
        } else {
          d[i] = w * 0.5;
        }
      }
    }
    return buf;
  }

  function createReverbIR(ctx, secs = 2.6, decay = 2.8) {
    const len = Math.floor(ctx.sampleRate * secs);
    const ir = ctx.createBuffer(2, len, ctx.sampleRate);
    for (let ch = 0; ch < 2; ch++) {
      const d = ir.getChannelData(ch);
      for (let i = 0; i < len; i++) {
        const env = Math.pow(1 - i / len, decay);
        d[i] = (Math.random() * 2 - 1) * env;
      }
    }
    return ir;
  }

  function initCinemaAudio() {
    if (audioCtx) { if (audioCtx.state === 'suspended') audioCtx.resume(); return; }
    audioCtx = new (window.AudioContext || window.webkitAudioContext)();
    const comp = audioCtx.createDynamicsCompressor();
    comp.threshold.value = -14; comp.ratio.value = 6; comp.attack.value = 0.004; comp.release.value = 0.18;

    // Console DAC warmth filter (11.5kHz in 16-bit mode, open 20kHz in Cinema mode)
    dacFilter = audioCtx.createBiquadFilter();
    dacFilter.type = 'lowpass';
    dacFilter.frequency.value = retro16 ? 11500 : 20000;
    dacFilter.Q.value = 0.7;

    masterGain = audioCtx.createGain();
    masterGain.gain.value = 0.72;

    const convolver = audioCtx.createConvolver();
    convolver.buffer = createReverbIR(audioCtx, 2.6, 2.8);
    wetGain = audioCtx.createGain();
    wetGain.gain.value = retro16 ? 0.18 : 0.38;

    recDest = audioCtx.createMediaStreamDestination();
    voiceGain = audioCtx.createGain();
    voiceGain.gain.value = 1.12;
    voiceGain.connect(comp);
    masterGain.connect(dacFilter);
    dacFilter.connect(comp);
    wetGain.connect(convolver);
    convolver.connect(comp);
    comp.connect(audioCtx.destination);
    comp.connect(recDest);

    // 1. Continuous Ocean Waves & Storm Wind Ambience
    const oceanSrc = audioCtx.createBufferSource();
    oceanSrc.buffer = createNoiseBuffer(audioCtx, 5.0, true);
    oceanSrc.loop = true;
    oceanFilter = audioCtx.createBiquadFilter();
    oceanFilter.type = 'lowpass'; oceanFilter.frequency.value = 420; oceanFilter.Q.value = 1.2;
    oceanGain = audioCtx.createGain(); oceanGain.gain.value = 0.0;
    oceanSrc.connect(oceanFilter); oceanFilter.connect(oceanGain);
    oceanGain.connect(masterGain); oceanGain.connect(wetGain);
    oceanSrc.start();

    // 2. Continuous 200-Drone Swarm Hum (detuned dual oscillators through bandpass)
    swarmOsc1 = audioCtx.createOscillator(); swarmOsc2 = audioCtx.createOscillator();
    swarmOsc1.type = 'sawtooth'; swarmOsc2.type = 'triangle';
    swarmOsc1.frequency.value = 148; swarmOsc2.frequency.value = 151.4;
    swarmFilter = audioCtx.createBiquadFilter();
    swarmFilter.type = 'bandpass'; swarmFilter.frequency.value = 340; swarmFilter.Q.value = 2.4;
    swarmGain = audioCtx.createGain(); swarmGain.gain.value = 0.0;
    swarmOsc1.connect(swarmFilter); swarmOsc2.connect(swarmFilter);
    swarmFilter.connect(swarmGain); swarmGain.connect(masterGain);
    swarmOsc1.start(); swarmOsc2.start();
  }

  // --- 16-BIT CONSOLE SYNTHESIS PRIMITIVES (YM2612 2-Op FM + SNES/PSG Pulse + Noise Kit) ---
  function play16BitFMBass(hz, dur, vol = 0.14) {
    const now = audioCtx.currentTime;
    const car = audioCtx.createOscillator(), mod = audioCtx.createOscillator();
    const modGain = audioCtx.createGain(), outGain = audioCtx.createGain();
    car.type = 'sine'; mod.type = 'sine';
    car.frequency.setValueAtTime(hz, now);
    mod.frequency.setValueAtTime(hz * 2.0, now); // 2:1 YM2612 metallic slap-bass ratio
    modGain.gain.setValueAtTime(hz * 3.4, now);
    modGain.gain.exponentialRampToValueAtTime(hz * 0.25, now + Math.min(0.11, dur));
    outGain.gain.setValueAtTime(0.001, now);
    outGain.gain.linearRampToValueAtTime(vol, now + 0.006);
    outGain.gain.exponentialRampToValueAtTime(0.0008, now + dur);
    mod.connect(modGain); modGain.connect(car.frequency);
    car.connect(outGain); outGain.connect(masterGain);
    car.start(now); mod.start(now);
    car.stop(now + dur + 0.02); mod.stop(now + dur + 0.02);
  }

  function play16BitLead(hz, dur, vol = 0.055, wave = 'square') {
    const now = audioCtx.currentTime;
    const o = audioCtx.createOscillator(), g = audioCtx.createGain();
    const lfo = audioCtx.createOscillator(), lfoG = audioCtx.createGain();
    o.type = wave;
    o.frequency.setValueAtTime(hz, now);
    // Classic 16-bit JRPG vibrato
    lfo.frequency.value = 6.2;
    lfoG.gain.value = hz * 0.008;
    lfo.connect(lfoG); lfoG.connect(o.frequency);
    g.gain.setValueAtTime(0.001, now);
    g.gain.linearRampToValueAtTime(vol, now + 0.012);
    g.gain.exponentialRampToValueAtTime(0.001, now + dur);
    o.connect(g); g.connect(masterGain); g.connect(wetGain);
    o.start(now); lfo.start(now);
    o.stop(now + dur + 0.02); lfo.stop(now + dur + 0.02);
  }

  function play16BitDrum(type) {
    const now = audioCtx.currentTime;
    if (type === 'kick') {
      const o = audioCtx.createOscillator(), g = audioCtx.createGain();
      o.type = 'triangle';
      o.frequency.setValueAtTime(145, now);
      o.frequency.exponentialRampToValueAtTime(40, now + 0.09);
      g.gain.setValueAtTime(0.22, now);
      g.gain.exponentialRampToValueAtTime(0.001, now + 0.13);
      o.connect(g); g.connect(masterGain);
      o.start(now); o.stop(now + 0.14);
    } else if (type === 'snare') {
      const ns = audioCtx.createBufferSource();
      ns.buffer = createNoiseBuffer(audioCtx, 0.14, false);
      const bp = audioCtx.createBiquadFilter();
      bp.type = 'bandpass'; bp.frequency.value = 1850; bp.Q.value = 1.2;
      const g = audioCtx.createGain();
      g.gain.setValueAtTime(0.14, now);
      g.gain.exponentialRampToValueAtTime(0.001, now + 0.11);
      ns.connect(bp); bp.connect(g); g.connect(masterGain); g.connect(wetGain);
      ns.start(now); ns.stop(now + 0.12);
    } else {
      const ns = audioCtx.createBufferSource();
      ns.buffer = createNoiseBuffer(audioCtx, 0.04, false);
      const hp = audioCtx.createBiquadFilter();
      hp.type = 'highpass'; hp.frequency.value = 6500;
      const g = audioCtx.createGain();
      g.gain.setValueAtTime(0.045, now);
      g.gain.exponentialRampToValueAtTime(0.001, now + 0.032);
      ns.connect(hp); hp.connect(g); g.connect(masterGain);
      ns.start(now); ns.stop(now + 0.036);
    }
  }

  function playPadChord(freqs, dur, vol, cutoff = 900) {
    const now = audioCtx.currentTime;
    if (retro16) {
      // SNES SPC700-style warm square+triangle chord bed (crisp, non-muddy)
      const f = audioCtx.createBiquadFilter();
      f.type = 'lowpass'; f.frequency.setValueAtTime(Math.min(cutoff * 1.15, 2200), now);
      const g = audioCtx.createGain();
      g.gain.setValueAtTime(0.0005, now);
      g.gain.linearRampToValueAtTime(vol * 0.72, now + 0.08);
      g.gain.exponentialRampToValueAtTime(0.0008, now + dur);
      f.connect(g); g.connect(masterGain); g.connect(wetGain);
      for (const hz of freqs) {
        const o = audioCtx.createOscillator();
        o.type = hz < 160 ? 'triangle' : 'square';
        o.frequency.value = hz;
        o.connect(f); o.start(now); o.stop(now + dur + 0.04);
      }
      return;
    }
    const f = audioCtx.createBiquadFilter();
    f.type = 'lowpass'; f.frequency.setValueAtTime(cutoff * 0.6, now);
    f.frequency.exponentialRampToValueAtTime(cutoff, now + dur * 0.45);
    f.frequency.exponentialRampToValueAtTime(cutoff * 0.5, now + dur);
    const g = audioCtx.createGain();
    g.gain.setValueAtTime(0.0005, now);
    g.gain.linearRampToValueAtTime(vol, now + dur * 0.30);
    g.gain.exponentialRampToValueAtTime(0.0008, now + dur);
    f.connect(g); g.connect(masterGain); g.connect(wetGain);
    for (const hz of freqs) {
      for (const det of [-5, 5]) {
        const o = audioCtx.createOscillator();
        o.type = 'sawtooth'; o.frequency.value = hz; o.detune.value = det;
        o.connect(f); o.start(now); o.stop(now + dur + 0.05);
      }
    }
  }

  function playAliasDropSFX() {
    const now = audioCtx.currentTime;
    if (retro16) {
      // Iconic 16-Bit Power-Up Fanfare + FM Sub-Boom!
      play16BitFMBass(73.4, 0.9, 0.28);
      const fanfare = [293.7, 370.0, 440.0, 587.3, 740.0, 880.0];
      fanfare.forEach((hz, idx) => {
        const t0 = now + idx * 0.075;
        const o = audioCtx.createOscillator(), g = audioCtx.createGain();
        o.type = 'square'; o.frequency.setValueAtTime(hz, t0);
        g.gain.setValueAtTime(0.001, t0);
        g.gain.linearRampToValueAtTime(0.09, t0 + 0.01);
        g.gain.exponentialRampToValueAtTime(0.001, t0 + (idx === fanfare.length - 1 ? 0.85 : 0.14));
        o.connect(g); g.connect(masterGain); g.connect(wetGain);
        o.start(t0); o.stop(t0 + 0.9);
      });
      return;
    }
    // Cinema Sub-Bass Boom (92Hz -> 28Hz)
    const sub = audioCtx.createOscillator(), sg = audioCtx.createGain();
    sub.type = 'sine';
    sub.frequency.setValueAtTime(92, now);
    sub.frequency.exponentialRampToValueAtTime(28, now + 1.6);
    sg.gain.setValueAtTime(0.55, now);
    sg.gain.exponentialRampToValueAtTime(0.001, now + 2.2);
    sub.connect(sg); sg.connect(masterGain); sg.connect(wetGain);
    sub.start(now); sub.stop(now + 2.3);

    // Metallic Bronze Shutter & 12-Rail Mechanical Deployment Sweep
    const ns = audioCtx.createBufferSource();
    ns.buffer = createNoiseBuffer(audioCtx, 2.2, false);
    const bp = audioCtx.createBiquadFilter();
    bp.type = 'bandpass'; bp.Q.value = 3.5;
    bp.frequency.setValueAtTime(220, now);
    bp.frequency.exponentialRampToValueAtTime(2800, now + 0.9);
    bp.frequency.exponentialRampToValueAtTime(520, now + 2.0);
    const ng = audioCtx.createGain();
    ng.gain.setValueAtTime(0.001, now);
    ng.gain.linearRampToValueAtTime(0.22, now + 0.12);
    ng.gain.exponentialRampToValueAtTime(0.001, now + 2.1);
    ns.connect(bp); bp.connect(ng); ng.connect(masterGain); ng.connect(wetGain);
    ns.start(now); ns.stop(now + 2.15);

    // Bright Heroic Brass Fifth Chord (D3 + A3 + D4 + F#4)
    playPadChord([146.8, 220.0, 293.7, 370.0], 3.8, 0.10, 2400);
  }

  function playSparkSFX() {
    const now = audioCtx.currentTime;
    if (retro16) {
      // Crisp 16-bit electric zap
      const o = audioCtx.createOscillator(), g = audioCtx.createGain();
      o.type = 'square';
      o.frequency.setValueAtTime(1600, now);
      o.frequency.exponentialRampToValueAtTime(280, now + 0.08);
      g.gain.setValueAtTime(0.06, now);
      g.gain.exponentialRampToValueAtTime(0.001, now + 0.09);
      o.connect(g); g.connect(masterGain);
      o.start(now); o.stop(now + 0.1);
      return;
    }
    const ns = audioCtx.createBufferSource();
    ns.buffer = createNoiseBuffer(audioCtx, 0.14, false);
    const hp = audioCtx.createBiquadFilter();
    hp.type = 'highpass'; hp.frequency.value = 3200;
    const g = audioCtx.createGain();
    g.gain.setValueAtTime(0.14, now);
    g.gain.exponentialRampToValueAtTime(0.001, now + 0.12);
    ns.connect(hp); hp.connect(g); g.connect(masterGain);
    ns.start(now); ns.stop(now + 0.13);
  }

  function playCrystalChime(freq) {
    const now = audioCtx.currentTime;
    const o = audioCtx.createOscillator(), g = audioCtx.createGain();
    o.type = retro16 ? 'square' : 'sine';
    o.frequency.setValueAtTime(freq, now);
    if (retro16) o.frequency.setValueAtTime(freq * 1.5, now + 0.055); // Classic 16-bit RPG 2-tone ping
    g.gain.setValueAtTime(0.001, now);
    g.gain.linearRampToValueAtTime(retro16 ? 0.032 : 0.045, now + 0.01);
    g.gain.exponentialRampToValueAtTime(0.0006, now + (retro16 ? 0.28 : 0.75));
    o.connect(g); g.connect(wetGain); g.connect(masterGain);
    o.start(now); o.stop(now + (retro16 ? 0.32 : 0.8));
  }

  // Heroic 16-Bit Melodic Motifs (D-minor Maritime -> Boss Alert -> D-Dorian Arcade -> D-Major Victory)
  const MELODY_MARITIME = [293.7, 0, 349.2, 440.0, 523.3, 0, 440.0, 349.2, 329.6, 0, 293.7, 261.6, 293.7, 0, 0, 0];
  const MELODY_BOSS     = [293.7, 311.1, 293.7, 415.3, 392.0, 311.1, 293.7, 277.2];
  const MELODY_HYPER    = [587.3, 0, 659.3, 587.3, 523.3, 440.0, 523.3, 587.3, 659.3, 0, 784.0, 659.3, 587.3, 523.3, 440.0, 0];
  const BASS_MARITIME   = [73.4, 73.4, 87.3, 110.0, 58.3, 58.3, 87.3, 116.5, 65.4, 65.4, 98.0, 130.8, 55.0, 55.0, 82.4, 110.0];
  const BASS_HYPER      = [73.4, 146.8, 73.4, 110.0, 87.3, 174.6, 87.3, 130.8, 65.4, 130.8, 65.4, 98.0, 98.0, 196.0, 110.0, 146.8];

  function tickAudio(t) {
    syncNarration(t);
    if (!audioEnabled || !audioCtx) return;
    const now = audioCtx.currentTime;

    if (!playing) {
      oceanGain.gain.setTargetAtTime(0.0, now, 0.12);
      swarmGain.gain.setTargetAtTime(0.0, now, 0.12);
      return;
    }

    // Broadcast-grade BGM auto-ducking while English TTS narrator is speaking
    if (masterGain) masterGain.gain.setTargetAtTime(isNarrationSpeaking ? 0.44 : 0.72, now, 0.14);

    const isAlert = t >= 43.0 && t < 62.0;
    const isInterior = t >= 74.0 && t < 99.5;
    const isHyper = t >= 62.2 && t < 110.0;

    // Smoothly adapt Console DAC & Reverb mix to retro16 mode
    if (dacFilter) dacFilter.frequency.setTargetAtTime(retro16 ? 11500 : 20000, now, 0.1);
    if (wetGain) wetGain.gain.setTargetAtTime(retro16 ? 0.18 : 0.38, now, 0.1);

    // 1. Dynamic Ocean Ambience (muffles naturally when camera flies inside the Ark!)
    const waveLfo = 0.65 + 0.35 * Math.sin(t * 0.85);
    const ambScale = retro16 ? 0.55 : 1.0;
    oceanFilter.frequency.setTargetAtTime(isInterior ? 160 : (360 + waveLfo * 320), now, 0.2);
    oceanGain.gain.setTargetAtTime((isInterior ? 0.08 : 0.24 * waveLfo) * ambScale, now, 0.2);

    // 2. Dynamic 200-Drone Swarm Hum
    const swarmLevel = smoothstep(24.0, 32.0, t) * (1 - smoothstep(109.0, 113.0, t));
    swarmGain.gain.setTargetAtTime(swarmLevel * (isAlert ? 0.095 : 0.055) * ambScale, now, 0.2);
    swarmFilter.frequency.setTargetAtTime(isAlert ? (420 + Math.sin(t * 14) * 140) : (isHyper ? 520 : 300), now, 0.1);

    // 3. One-shot $ alias git=arks Drop + Mechanical Rail Deployment!
    if (t < 61.5) aliasDropped = false;
    if (!aliasDropped && t >= 62.1 && t < 64.0) {
      aliasDropped = true;
      playAliasDropSFX();
    }

    // 4. Random Electric Sparks during CH.04 .git/index.lock Bottleneck
    if (isAlert && now - lastSparkTime > (0.28 + Math.random() * 0.45)) {
      lastSparkTime = now;
      playSparkSFX();
    }

    // 5. Evolving Chords (every 4 seconds)
    const chordSlot = Math.floor(t / 4.0);
    if (chordSlot !== lastPadChord) {
      lastPadChord = chordSlot;
      if (isAlert) {
        playPadChord([73.4, 103.8, 146.8, 207.7], 4.2, 0.055, 850);
      } else if (t >= 112.0) {
        playPadChord([73.4, 146.8, 220.0, 293.7, 370.0], 5.5, 0.075, 1600);
      } else if (isHyper) {
        const prog = [
          [73.4, 146.8, 220.0, 261.6, 329.6],
          [87.3, 174.6, 220.0, 261.6, 329.6],
          [65.4, 130.8, 196.0, 246.9, 329.6],
          [98.0, 196.0, 246.9, 293.7, 329.6],
        ];
        playPadChord(prog[chordSlot % 4], 4.4, 0.068, isInterior ? 1850 : 1400);
      } else {
        const prog = [
          [73.4, 146.8, 174.6, 220.0],
          [58.3, 116.5, 174.6, 233.1],
          [65.4, 130.8, 196.0, 261.6],
          [55.0, 110.0, 164.8, 220.0],
        ];
        playPadChord(prog[chordSlot % 4], 4.4, 0.065, 950);
      }
    }

    // 6. Step Sequencer (16-Bit FM/PSG Groove vs Cinema Pulse)
    if (now < nextStepTime) return;
    const stepDur = isHyper ? 0.145 : (isAlert ? 0.175 : 0.22);
    nextStepTime = now + stepDur;
    stepIndex++;

    if (retro16) {
      // === 16-BIT CONSOLE SOUNDTRACK ENGINE ===
      // A. 16-Bit Drum Kit (Kick + Snare + Hi-Hat)
      if (t < 113.5) {
        if (stepIndex % 4 === 0) play16BitDrum('kick');
        if (stepIndex % 4 === 2 && (t >= 16.0 || isAlert)) play16BitDrum('snare');
        if (stepIndex % 2 === 1 && (t >= 26.0 || isHyper)) play16BitDrum('hat');
      }
      // B. YM2612 2-Op FM Slap Bassline
      if (t < 114.0) {
        const bassHz = isAlert
          ? (stepIndex % 2 === 0 ? 73.4 : 103.8)
          : (isHyper ? BASS_HYPER[stepIndex % BASS_HYPER.length] : BASS_MARITIME[stepIndex % BASS_MARITIME.length]);
        play16BitFMBass(bassHz, stepDur * 0.92, isAlert ? 0.15 : 0.125);
      }
      // C. 16-Bit Square/Pulse Heroic Lead Melody
      if (t < 113.0) {
        if (isAlert) {
          const hz = MELODY_BOSS[stepIndex % MELODY_BOSS.length];
          if (hz > 0) play16BitLead(hz, stepDur * 0.85, 0.055, 'sawtooth');
        } else if (isHyper) {
          const hz = MELODY_HYPER[stepIndex % MELODY_HYPER.length];
          if (hz > 0) play16BitLead(hz, stepDur * 1.4, 0.058, 'square');
        } else if (t >= 4.0) {
          const hz = MELODY_MARITIME[stepIndex % MELODY_MARITIME.length];
          if (hz > 0) play16BitLead(hz, stepDur * 1.6, 0.048, 'square');
        }
      }
      // D. Crisp 16-Bit Fast Arpeggio Counterpoint (CH.03 & CH.05-07)
      if ((t >= 26.0 && t < 43.0) || (t >= 62.5 && t < 110.0)) {
        const arpScale = [293.7, 349.2, 440.0, 523.3, 587.3, 659.3, 523.3, 440.0];
        play16BitLead(arpScale[stepIndex % arpScale.length] * 2.0, stepDur * 0.7, 0.024, 'triangle');
      }
      // E. 16-Bit RPG Crystal Chimes inside CH.06 Cathedral
      if (isInterior && stepIndex % 4 === 0) {
        const chimes = [1174.7, 1318.5, 1568.0, 1760.0];
        playCrystalChime(chimes[(stepIndex >> 2) % chimes.length]);
      }
      return;
    }

    // === CINEMA ORCHESTRAL SYNTH ENGINE ===
    if (stepIndex % 2 === 0 && t < 114.0) {
      const k = audioCtx.createOscillator(), kg = audioCtx.createGain();
      k.type = isAlert ? 'sawtooth' : 'triangle';
      const baseHz = isAlert ? 73.4 : (isHyper ? 73.4 : 65.4);
      k.frequency.setValueAtTime(baseHz * (stepIndex % 4 === 0 ? 1.5 : 1.0), now);
      k.frequency.exponentialRampToValueAtTime(baseHz * 0.55, now + 0.14);
      kg.gain.setValueAtTime(isAlert ? 0.14 : 0.11, now);
      kg.gain.exponentialRampToValueAtTime(0.001, now + 0.18);
      k.connect(kg); kg.connect(masterGain);
      k.start(now); k.stop(now + 0.19);
    }

    if (isAlert && stepIndex % 4 === 0) {
      const al = audioCtx.createOscillator(), ag = audioCtx.createGain();
      al.type = 'sawtooth'; al.frequency.setValueAtTime(622.25, now);
      al.frequency.linearRampToValueAtTime(554.37, now + 0.22);
      ag.gain.setValueAtTime(0.045, now); ag.gain.exponentialRampToValueAtTime(0.001, now + 0.24);
      al.connect(ag); ag.connect(wetGain); ag.connect(masterGain);
      al.start(now); al.stop(now + 0.25);
    }

    if ((t >= 26.0 && t < 43.0) || (t >= 62.5 && t < 110.0)) {
      const arpScale = [293.7, 349.2, 440.0, 523.3, 587.3, 659.3, 523.3, 440.0];
      const hz = arpScale[stepIndex % arpScale.length];
      const o = audioCtx.createOscillator(), g = audioCtx.createGain();
      o.type = isHyper ? 'triangle' : 'sine';
      o.frequency.setValueAtTime(hz, now);
      g.gain.setValueAtTime(0.001, now);
      g.gain.linearRampToValueAtTime(isHyper ? 0.055 : 0.032, now + 0.015);
      g.gain.exponentialRampToValueAtTime(0.0008, now + stepDur * 1.4);
      o.connect(g); g.connect(masterGain); g.connect(wetGain);
      o.start(now); o.stop(now + stepDur * 1.5);
    }

    if (isInterior && stepIndex % 3 === 0) {
      const chimes = [1174.7, 1318.5, 1568.0, 1760.0, 2093.0];
      playCrystalChime(chimes[stepIndex % chimes.length]);
    }
  }

  let playing = true, simTime = 0.0, lastMs = performance.now(), scrubbing = false;
  const btnRetro = document.getElementById('arks-btn-retro');
  function setRetroMode(on) {
    retro16 = !!on;
    btnRetro.textContent = retro16 ? '16-BIT' : 'CINEMA';
    btnRetro.classList.toggle('active', retro16);
    lastPadChord = -1;
    if (qaMode) render3D(simTime);
  }
  btnRetro.addEventListener('click', () => setRetroMode(!retro16));


  btnPlay.addEventListener('click', () => {
    playing = !playing;
    btnPlay.textContent = playing ? '⏸' : '▶';
    btnPlay.classList.toggle('active', playing);
    if (!playing) {
      stopStudioVoice();
    } else {
      lastCueIdx = -1;
    }
  });
  const elSoundCta = document.getElementById('arks-sound-cta');
  btnAudio.addEventListener('click', () => {
    if (elSoundCta) elSoundCta.classList.add('arks-hidden');
    audioEnabled = !audioEnabled;
    if (audioEnabled) { initCinemaAudio(); lastPadChord = -1; }
    btnAudio.textContent = audioEnabled ? '🔊' : '🔇';
    btnAudio.classList.toggle('active', audioEnabled);
  });

  if (elSoundCta) {
    elSoundCta.addEventListener('click', () => {
      elSoundCta.classList.add('arks-hidden');
      if (!playing) {
        playing = true;
        btnPlay.textContent = '⏸';
        btnPlay.classList.add('active');
      }
      initCinemaAudio();
      if (!audioEnabled) {
        audioEnabled = true;
        lastPadChord = -1;
        btnAudio.textContent = '🔊';
        btnAudio.classList.add('active');
      }
      if (!voiceEnabled) {
        voiceEnabled = true;
        btnVoice.classList.add('active');
        lastCueIdx = -1;
        stopStudioVoice();
        syncNarration(simTime, true);
      }
    });
  }

  const elTelemetryChip = document.getElementById('arks-telemetry-chip');
  if (elTelemetryChip) {
    elTelemetryChip.addEventListener('click', () => {
      const curCh = getChapter(simTime);
      const curIdx = CHAPTERS.indexOf(curCh);
      const nextCh = CHAPTERS[(curIdx + 1) % CHAPTERS.length];
      simTime = nextCh.t + 0.1;
      lastPadChord = -1;
      lastCueIdx = -1;
      stopStudioVoice();
      syncHeroUI(simTime);
      if (qaMode) render3D(simTime, envTime);
      if (voiceEnabled && playing) syncNarration(simTime, true);
    });
  }


  if (window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches) {
    playing = false;
    simTime = 20.0;
    btnPlay.textContent = '▶';
    btnPlay.classList.remove('active');
    syncHeroUI(simTime);
  }

  document.querySelectorAll('.arks-cam-btn').forEach(b => b.addEventListener('click', () => {
    camMode = b.dataset.cam;
    canvas.classList.toggle('arks-free-orbit', camMode === 'free');
    document.querySelectorAll('.arks-cam-btn').forEach(x => x.classList.toggle('active', x === b));
  }));

  function scrub(cx) {
    const r = elRail.getBoundingClientRect();
    simTime = clamp((cx - r.left) / r.width, 0, 1) * DURATION;
    lastPadChord = -1; lastCueIdx = -1;
    stopStudioVoice();
    syncHeroUI(simTime);
  }
  elTimeline.addEventListener('pointerdown', e => { scrubbing = true; scrub(e.clientX); });
  window.addEventListener('pointermove', e => { if (scrubbing) scrub(e.clientX); });
  window.addEventListener('pointerup', () => { scrubbing = false; });
  window.addEventListener('keydown', e => {
    if (e.code === 'Escape' && qsModal && !qsModal.classList.contains('arks-hidden')) {
      closeQuickstart();
      return;
    }
    if (qsModal && !qsModal.classList.contains('arks-hidden')) return;
    const tag = (document.activeElement && document.activeElement.tagName || '').toLowerCase();
    if (tag === 'input' || tag === 'textarea' || tag === 'select' || !stageVisible) return;
    if (e.code === 'Space') { e.preventDefault(); btnPlay.click(); }
    if (e.code === 'KeyR')  { setRetroMode(!retro16); }
    if (e.code === 'KeyC')  { btnCC.click(); }
    if (e.code === 'ArrowRight') { simTime = clamp(simTime + 5, 0, DURATION); lastPadChord = -1; lastCueIdx = -1; stopStudioVoice(); syncHeroUI(simTime); }
    if (e.code === 'ArrowLeft')  { simTime = clamp(simTime - 5, 0, DURATION); lastPadChord = -1; lastCueIdx = -1; stopStudioVoice(); syncHeroUI(simTime); }
  });

  // 60fps WebM Recorder with Live Web Audio Soundtrack + Studio Voiceover Muxing!
  let recorder = null, recChunks = [];
  btnRecord.addEventListener('click', () => {
    if (recorder && recorder.state === 'recording') { recorder.stop(); return; }
    try {
      const videoStream = canvas.captureStream(60);
      const tracks = [...videoStream.getVideoTracks()];
      if ((audioEnabled || voiceEnabled) && recDest) tracks.push(...recDest.stream.getAudioTracks());
      const combined = new MediaStream(tracks);
      const mime = MediaRecorder.isTypeSupported('video/webm;codecs=vp9,opus')
        ? 'video/webm;codecs=vp9,opus'
        : (MediaRecorder.isTypeSupported('video/webm;codecs=vp9') ? 'video/webm;codecs=vp9' : 'video/webm');
      recorder = new MediaRecorder(combined, { mimeType: mime, videoBitsPerSecond: 10_000_000 });
      recChunks = [];
      recorder.ondataavailable = e => { if (e.data.size > 0) recChunks.push(e.data); };
      recorder.onstop = () => {
        const a = document.createElement('a'); a.href = URL.createObjectURL(new Blob(recChunks, { type: 'video/webm' }));
        a.download = retro16 ? 'arks-hero-120s-16bit.webm' : 'arks-hero-120s-cinema.webm'; a.click();
        btnRecord.textContent = '⏺'; btnRecord.classList.remove('recording');
      };
      recorder.start(); btnRecord.textContent = '⏹'; btnRecord.classList.add('recording');
      if (!playing) btnPlay.click();
    } catch (err) { alert('WebM recording unsupported: ' + err.message); }
  });

  let qaMode = false, qaCamOverride = null, envTime = 0.0;
  window.__setRetro = (on) => setRetroMode(on);
  window.__renderAt = (sec, envSec) => {
    qaMode = true;
    qaCamOverride = null;
    playing = false;
    simTime = clamp(sec, 0, DURATION);
    envTime = envSec !== undefined ? envSec : simTime;
    render3D(simTime, envTime);
    syncHeroUI(simTime);
  };
  window.__inspectCam = (sec, eye, target, fov = 42) => {
    qaMode = true;
    qaCamOverride = { eye, target, up: [0, 1, 0], fov };
    playing = false;
    simTime = clamp(sec, 0, DURATION);
    envTime = simTime;
    render3D(simTime, envTime);
    syncHeroUI(simTime);
  };

  let stageVisible = true;
  if (typeof IntersectionObserver !== 'undefined') {
    new IntersectionObserver(entries => {
      const vis = entries[0] ? entries[0].isIntersecting : true;
      if (vis === stageVisible) return;
      stageVisible = vis;
      if (!stageVisible) {
        stopStudioVoice();
      } else {
        lastMs = performance.now();
        requestAnimationFrame(frame);
      }
    }, { threshold: 0.05 }).observe(stage);
  }

  function frame(now) {
    if (qaMode || !stageVisible) return;
    const dt = Math.min(0.05, (now - lastMs) / 1000);
    lastMs = now;
    if (playing && !scrubbing) {
      const timeScale = getNarrationTimeScale(simTime);
      simTime += dt * timeScale;
      envTime += dt;
      if (simTime >= DURATION) {
        simTime -= DURATION;
        lastPadChord = -1;
        lastCueIdx = -1;
      }
    }
    render3D(simTime, envTime);
    syncHeroUI(simTime);
    tickAudio(simTime);
    requestAnimationFrame(frame);
  }
  requestAnimationFrame(frame);
})();