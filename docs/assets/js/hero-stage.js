/* arks Keynote Dynamic Slide Hero — Zero-WebGL2 2D Canvas Engine (CSP-Strict, Zero-Leak) */
(function () {
  'use strict';

  const heroEl = document.getElementById('arks-hero-section');
  const canvasWrap = document.getElementById('arks-canvas-wrap');
  const canvas = document.getElementById('arks-motion-canvas');
  if (!heroEl || !canvasWrap || !canvas) return;
  const ctx = canvas.getContext('2d');
  if (!ctx) return;

  const audioBase = (heroEl.dataset.audioBase || '/assets/audio/hero/en').replace(/\/+$/, '');
  const logoSrc = heroEl.dataset.logoSrc || '/assets/icons/arks-icon-mono.svg';
  const logoDarkSrc = heroEl.dataset.logoDarkSrc || '/assets/icons/arks-icon-dark.svg';

  const ac = new AbortController();
  const { signal } = ac;

  // Load transparent vector Ark marks (dark ink for light cards, light ink for dark cards)
  let logoImg = null;
  let logoReady = false;
  if (logoSrc) {
    logoImg = new Image();
    logoImg.decoding = 'async';
    logoImg.onload = () => {
      logoReady = true;
      draw();
    };
    logoImg.src = logoSrc;
  }
  let logoDarkImg = null;
  let logoDarkReady = false;
  if (logoDarkSrc) {
    logoDarkImg = new Image();
    logoDarkImg.decoding = 'async';
    logoDarkImg.onload = () => {
      logoDarkReady = true;
      draw();
    };
    logoDarkImg.src = logoDarkSrc;
  }

  // ---------------------------------------------------------------------------
  // 8 Context-Verified Arks Slides + 16 Receipt-Accurate Studio Cues (Option B)
  // ---------------------------------------------------------------------------
  const SLIDES = [
    { id: '01 / 08 · ARKS FOR GIT',      title: 'Git built for concurrent agents.',    scene: 'fleet',   engine: 'arks'    },
    { id: '02 / 08 · ZERO WRAPPER',      title: 'One Rust binary. Same .git on disk.', scene: 'native',  engine: 'arks'    },
    { id: '03 / 08 · AGENT SWARM LOAD',  title: '100+ agents hit one repository.',     scene: 'surge',   engine: 'arks'    },
    { id: '04 / 08 · STOCK GIT LOCK',    title: 'Stock Git slams into index.lock.',    scene: 'lock',    engine: 'git'     },
    { id: '05 / 08 · ARKS CORE',         title: 'One alias clears lock thrash.',       scene: 'rails',   engine: 'arks'    },
    { id: '06 / 08 · ARKS KINETIC',      title: 'Dual-plane Kinetic. Instant undo.',   scene: 'kinetic', engine: 'kinetic' },
    { id: '07 / 08 · ONE NATIVE BINARY', title: 'Core, Hub, Serve & UI. Zero Node.',   scene: 'tiers',   engine: 'kinetic' },
    { id: '08 / 08 · LIVE COMPARISON',   title: 'Compare all three engines live.',     scene: 'kinetic', engine: 'kinetic' },
  ];

  const CUES = [
    { idx:  0, ch: 0, dur:  6.744, gap: 0.55,
      summary: 'Deterministic Git-compatible revision layer for concurrent coding sessions — not an agent framework.',
      spoken: 'Imagine dozens of automated coding sessions and developers all committing into the exact same repository at the same time.' },
    { idx:  1, ch: 0, dur:  9.144, gap: 0.95,
      summary: 'Agent Revision Kinetic System — drop-in <code class="arks-inline-code">git</code> &amp; <code class="arks-inline-code">gh</code> in Rust, keeping the exact same <code class="arks-inline-code">.git</code> on disk.',
      spoken: 'Meet arks for Git — the Agent Revision Kinetic System — a deterministic Rust revision layer built for parallel work, without replacing your standard Git folder.' },
    { idx:  2, ch: 1, dur:  7.968, gap: 0.55,
      summary: 'One native Rust binary — 185 verified Arks Core commands and 171 Arks Hub commands with zero <code class="arks-inline-code">git</code>/<code class="arks-inline-code">gh</code> spawns.',
      spoken: 'It ships as one single native binary, never a thin wrapper, so it never shells out to stock Git or the GitHub CLI behind the scenes.' },
    { idx:  3, ch: 1, dur: 10.056, gap: 0.95,
      summary: 'Your <code class="arks-inline-code">.git</code> folder stays 100% standard — objects, packfiles, reftables, LFS &amp; SSH/PGP signing untouched.',
      spoken: 'Your existing Git directory on disk stays completely standard: objects, packfiles, reftables, large file storage, and commit signatures all stay untouched.' },
    { idx:  4, ch: 2, dur:  7.704, gap: 0.55,
      summary: 'Hundreds of parallel agent sessions branch, index, and commit into one shared repository simultaneously.',
      spoken: 'Now turn up the concurrency. Up to a hundred parallel sessions start branching, indexing, and committing into the same repository.' },
    { idx:  5, ch: 2, dur:  5.280, gap: 0.95,
      summary: 'Watch what happens when Stock Git funnels every single agent through one global <code class="arks-inline-code">.git/index.lock</code>.',
      spoken: 'Watch what happens when classic Git funnels every single writer through one global index lock file.' },
    { idx:  6, ch: 3, dur:  6.192, gap: 0.55,
      summary: 'Concurrent agents collide on <code class="arks-inline-code">.git/index.lock</code> — <code class="arks-inline-code">fatal: File exists</code> slams the gate shut.',
      spoken: 'The moment two writers collide on that single lock file, the gate slams shut with a fatal file-exists error.' },
    { idx:  7, ch: 3, dur:  5.328, gap: 0.95,
      summary: 'Retries pile up, worktrees stall, and your parallel agent swarm grinds to a halt.',
      spoken: 'Retries pile up, worktrees stall, and your entire parallel workflow grinds to a halt.' },
    { idx:  8, ch: 4, dur:  5.088, gap: 0.55,
      summary: 'Adopt Arks Core with zero migration: run <code class="arks-inline-code">$ alias git=arks</code> on any existing repository.',
      spoken: 'Now switch with zero migration — one simple shell alias, pointing Git straight to arks.' },
    { idx:  9, ch: 4, dur:  7.752, gap: 0.95,
      summary: 'Scoped leases, batched writes, sharded refs, and shared-index clear contention on your same <code class="arks-inline-code">.git</code>.',
      spoken: 'Scoped leases, batched writes, sharded references, and a shared index clear the contention while keeping your Git folder completely standard.' },
    { idx: 10, ch: 5, dur:  6.216, gap: 0.55,
      summary: 'Opt into Arks Kinetic (<code class="arks-inline-code">arks kinetic enable</code>): hundreds of agents write live into a dual-plane graph.',
      spoken: 'Ready for more? Opt in with arks kinetic enable, and the engine splits cleanly into two isolated planes.' },
    { idx: 11, ch: 5, dur:  8.472, gap: 0.55,
      summary: 'Colliding edits fork automatically into <code class="arks-inline-code">.git/arks/kinetic/</code> while clean <code class="arks-inline-code">push --onto</code> commits stream into pure <code class="arks-inline-code">.git</code>.',
      spoken: 'Conflicting edits fork safely into the upper sidecar as amber diamonds — zero sessions stall, while clean Git commits project straight down below.' },
    { idx: 12, ch: 5, dur:  6.984, gap: 0.95,
      summary: 'Lock-free 64-proc <code class="arks-inline-code">K-Journal</code> records every write — <code class="arks-inline-code">arks undo</code> rewinds stacks cleanly in milliseconds.',
      spoken: 'Every action writes to a lock-free operation journal, so one arks undo command rewinds your stack cleanly without losing a byte.' },
    { idx: 13, ch: 6, dur:  9.648, gap: 0.55,
      summary: 'Arks Core, Arks Kinetic, Arks Hub, Arks Serve (HTTP/SSH/TLS), and embedded Zero-Node <code class="arks-inline-code">arks ui</code> in one binary.',
      spoken: 'Everything lives in one native Rust binary: your daily CLI, background daemon, self-hosted forge server, and a browser graph interface with zero Node runtime.' },
    { idx: 14, ch: 6, dur:  9.912, gap: 0.95,
      summary: 'Clean-room verified in Docker — 185/185 CLI commands, 100-agent workspaces, and 0/140 OSV CVEs.',
      spoken: 'Every command and mode is clean-room verified in Docker — full parity across one hundred eighty-five Git commands, full Git interop, and zero known security advisories.' },
    { idx: 15, ch: 7, dur: 10.296, gap: 1.80,
      summary: 'Toggle Stock Git, Arks Core, and Arks Kinetic below — inject a conflict or run <code class="arks-inline-code">arks undo</code>.',
      spoken: 'Try it right here. Toggle between Stock Git, Arks Core, and Arks Kinetic — inject a conflict, or run arks undo to see how hundreds of concurrent agents respond.' },
  ];

  let DURATION = 0;
  CUES.forEach((c) => {
    c.t = DURATION;
    c.end = DURATION + c.dur;
    DURATION += c.dur + c.gap;
    if (SLIDES[c.ch].firstCue == null) {
      SLIDES[c.ch].firstCue = c.idx;
      SLIDES[c.ch].t = c.t;
    }
  });

  const SWARM_COLORS = ['#f97316', '#0ea5e9', '#eab308', '#f43f5e', '#3b82f6', '#8b5cf6'];
  const SESSIONS = [
    { id: 'S1', color: '#f97316', tint: '#ffedd5' },
    { id: 'S2', color: '#0ea5e9', tint: '#e0f2fe' },
    { id: 'S3', color: '#eab308', tint: '#fef9c3' },
    { id: 'S4', color: '#f43f5e', tint: '#ffe4e6' },
    { id: 'S5', color: '#3b82f6', tint: '#dbeafe' },
    { id: 'S6', color: '#8b5cf6', tint: '#ede9fe' },
  ];

  const prefersReduced = Boolean(window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches);

  const SWARM_COUNT = 48;
  const swarmDots = Array.from({ length: SWARM_COUNT }, (_, i) => ({
    lane: i % 6,
    phase: (i * 0.137) % 1,
    speed: 0.34 + ((i * 7) % 11) * 0.032,
    jitter: ((i * 19) % 13 - 6) * 1.4,
    color: SWARM_COLORS[i % SWARM_COLORS.length],
    isConflict: i % 11 === 0,
  }));

  const state = {
    storyPlaying: true,
    reducedMotion: prefersReduced,
    inViewport: true,
    tabVisible: !document.hidden,
    sandboxMode: false,
    rafId: 0,
    staticTimer: 0,
    staticLast: 0,
    lastFrame: 0,
    t: 0,
    slideIdx: 0,
    cueIdx: 0,
    cuePhase: 'silent',
    cueElapsed: 0,
    gapRemaining: 0,
    cue12UndoFired: false,
    voiceOn: false,
    voiceToken: 0,
    voiceStartCtxTime: 0,
    voiceActiveDur: 0,
    voiceSpeaking: false,
    scene: 'fleet',
    engine: 'arks',
    clock: 0,
    sceneAlpha: 1,
    conflictTimer: 0,
    undoTimer: 0,
    opSeq: 42,
    kineticStepTimer: 0,
    dagScroll: 0,
    dagNodes: [
      { uid: 'k-2b1a', conflict: false, color: '#0ea5e9', age: 1 },
      { uid: 'k-5c8e', conflict: false, color: '#f97316', age: 1 },
      { uid: 'k-7d4f', conflict: true,  color: '#fbbf24', age: 1 },
      { uid: 'k-9a3c', conflict: false, color: '#8b5cf6', age: 1 },
      { uid: 'k-1f8b', conflict: false, color: '#22c55e', age: 1 },
    ],
    opTape: [
      { op: 39, conflict: false },
      { op: 40, conflict: true  },
      { op: 41, conflict: false },
      { op: 42, conflict: false },
    ],
    gitHeadColors: ['#0ea5e9', '#f97316', '#8b5cf6', '#3b82f6', '#22c55e'],
    dropPulses: [0.15, 0.62],
    headRipple: 0,
    committedCount: 148,
  };

  function pushLiveKineticOp(forceConflict) {
    state.opSeq++;
    state.committedCount += forceConflict ? 0 : 3;
    const uid = 'k-' + Math.floor(0x1000 + Math.random() * 0xefff).toString(16);
    const col = forceConflict ? '#fbbf24' : SWARM_COLORS[state.opSeq % SWARM_COLORS.length];
    state.dagNodes.push({ uid, conflict: Boolean(forceConflict), color: col, age: 0 });
    if (state.dagNodes.length > 5) state.dagNodes.shift();
    state.opTape.push({ op: state.opSeq, conflict: Boolean(forceConflict) });
    if (state.opTape.length > 4) state.opTape.shift();
    state.dagScroll = 1;
    if (!forceConflict) {
      if (state.dropPulses.length < 4) state.dropPulses.push(0.01);
      state.gitHeadColors.push(col);
      if (state.gitHeadColors.length > 5) state.gitHeadColors.shift();
      state.headRipple = 1;
    }
  }

  // ---------------------------------------------------------------------------
  // Web Audio Engine: Lazy-Fetched Audio-Master Sequencer (Zero Base64 Bloat)
  // ---------------------------------------------------------------------------
  let audioCtx = null;
  let activeVoiceSrc = null;
  const decodedCues = new Map();
  const pendingCues = new Map();
  const decodedFx = {};
  const activeTimers = new Set();

  function schedule(fn, ms) {
    const id = setTimeout(() => { activeTimers.delete(id); fn(); }, ms);
    activeTimers.add(id);
    return id;
  }

  function ensureAudio() {
    const Ctx = window.AudioContext || window.webkitAudioContext;
    if (!Ctx) return null;
    if (!audioCtx) audioCtx = new Ctx();
    if (audioCtx.state === 'suspended') audioCtx.resume().catch(() => {});
    return audioCtx;
  }

  function stopStudioVoice() {
    state.voiceToken++;
    state.voiceSpeaking = false;
    state.voiceActiveDur = 0;
    if (activeVoiceSrc) {
      try { activeVoiceSrc.onended = null; activeVoiceSrc.stop(); activeVoiceSrc.disconnect(); } catch (_) {}
      activeVoiceSrc = null;
    }
    updateEqVisual();
  }

  function fetchAndDecode(url) {
    const ctxA = ensureAudio();
    if (!ctxA) return Promise.resolve(null);
    return fetch(url, { signal })
      .then((res) => (res.ok ? res.arrayBuffer() : null))
      .then((ab) => (ab ? ctxA.decodeAudioData(ab) : null))
      .catch(() => null);
  }

  function preloadStoryCue(idx) {
    if (idx < 0 || idx >= CUES.length) return Promise.resolve(null);
    if (decodedCues.has(idx)) return Promise.resolve(decodedCues.get(idx));
    if (pendingCues.has(idx)) return pendingCues.get(idx);
    const url = audioBase + '/cue_' + String(idx).padStart(2, '0') + '.mp3';
    const p = fetchAndDecode(url).then((buf) => {
      pendingCues.delete(idx);
      if (buf) decodedCues.set(idx, buf);
      return buf;
    });
    pendingCues.set(idx, p);
    return p;
  }

  function playDecodedBuffer(buf, opts) {
    const ctxA = ensureAudio();
    if (!ctxA || !buf) return;
    const isStory = Boolean(opts && opts.story);
    const myToken = isStory ? opts.token : ++state.voiceToken;

    if (activeVoiceSrc) {
      try { activeVoiceSrc.onended = null; activeVoiceSrc.stop(); activeVoiceSrc.disconnect(); } catch (_) {}
      activeVoiceSrc = null;
    }

    const src = ctxA.createBufferSource();
    const g = ctxA.createGain();
    src.buffer = buf;
    g.gain.setValueAtTime(0.95, ctxA.currentTime);
    src.connect(g);
    g.connect(ctxA.destination);
    activeVoiceSrc = src;

    state.voiceSpeaking = true;
    if (isStory) {
      state.cuePhase = 'speaking';
      state.voiceStartCtxTime = ctxA.currentTime;
      state.voiceActiveDur = buf.duration;
      state.cueElapsed = 0;
      if (opts.cueIdx + 1 < CUES.length) preloadStoryCue(opts.cueIdx + 1);
    }
    updateEqVisual();

    src.onended = () => {
      try { src.disconnect(); g.disconnect(); } catch (_) {}
      if (activeVoiceSrc === src) {
        activeVoiceSrc = null;
        state.voiceSpeaking = false;
        updateEqVisual();
      }
      if (isStory && myToken === state.voiceToken && state.cueIdx === opts.cueIdx) {
        state.cueElapsed = buf.duration;
        if (state.storyPlaying) {
          state.cuePhase = 'gap';
          state.gapRemaining = CUES[opts.cueIdx].gap;
        } else {
          state.cuePhase = 'silent';
        }
      }
    };
    src.start(0);
  }

  function decodeAndPlayStoryCue(idx, token) {
    if (!state.voiceOn) { state.cuePhase = 'silent'; return; }
    state.cuePhase = 'decoding';
    preloadStoryCue(idx).then((buf) => {
      if (token !== state.voiceToken || !state.voiceOn || state.cueIdx !== idx) return;
      if (!buf) { state.cuePhase = 'silent'; return; }
      playDecodedBuffer(buf, { story: true, cueIdx: idx, token });
    });
  }

  function playFxCallout(key) {
    if (!state.voiceOn) return;
    if (decodedFx[key]) {
      playDecodedBuffer(decodedFx[key], { story: false });
      return;
    }
    const url = audioBase + '/fx_' + key + '.mp3';
    fetchAndDecode(url).then((buf) => {
      if (buf) {
        decodedFx[key] = buf;
        if (state.voiceOn) playDecodedBuffer(buf, { story: false });
      }
    });
  }

  // ---------------------------------------------------------------------------
  // DOM References
  // ---------------------------------------------------------------------------
  const elSr = document.getElementById('arks-sr-announcer');
  const elSlideEq = document.getElementById('arks-slide-eq');
  const elKicker = document.getElementById('arks-slide-kicker');
  const elCueBadge = document.getElementById('arks-slide-cue-badge');
  const elLargeText = document.getElementById('arks-hero-title');
  const elSummaryText = document.getElementById('arks-hero-summary');
  const elTimeline = document.getElementById('arks-timeline');
  const elTimelineFill = document.getElementById('arks-timeline-fill');
  const elTimeReadout = document.getElementById('arks-time-readout');
  const elTranscript = document.getElementById('arks-transcript-list');
  const transcriptModal = document.getElementById('arks-transcript-modal');
  const qsModal = document.getElementById('arks-qs-modal');
  const btnPlay = document.getElementById('arks-btn-play');
  const icPlay = document.getElementById('arks-ic-play');
  const btnPrev = document.getElementById('arks-btn-prev');
  const btnNext = document.getElementById('arks-btn-next');
  const btnStart = document.getElementById('arks-btn-start');
  const btnVoiceCta = document.getElementById('arks-btn-voice-cta');
  const elVoiceLbl = document.getElementById('arks-voice-cta-label');
  const btnVoiceIcon = document.getElementById('arks-btn-voice-icon');
  const icVol = document.getElementById('arks-ic-vol');
  const btnMotion = document.getElementById('arks-btn-motion');
  const btnTranscript = document.getElementById('arks-btn-transcript');
  const btnTranscriptClose = document.getElementById('arks-btn-transcript-close');
  const btnQsClose = document.getElementById('arks-qs-close');
  const engBtns = Array.from(document.querySelectorAll('.arks-eng-btn'));

  function announce(msg) { if (elSr) elSr.textContent = msg; }
  function fmtTime(sec) {
    const s = Math.max(0, Math.floor(sec));
    return String(Math.floor(s / 60)).padStart(2, '0') + ':' + String(s % 60).padStart(2, '0');
  }

  function updatePlayIcon() {
    btnPlay.setAttribute('aria-pressed', String(state.storyPlaying));
    icPlay.innerHTML = state.storyPlaying
      ? '<rect x="3" y="2.5" width="3.5" height="11" rx="1"/><rect x="9.5" y="2.5" width="3.5" height="11" rx="1"/>'
      : '<path d="M4 2.5L13.2 8 4 13.5V2.5z"/>';
  }

  function updateEqVisual() {
    const active = !state.reducedMotion && (state.voiceSpeaking || (state.storyPlaying && !state.voiceOn));
    elSlideEq.classList.toggle('arks-eq-paused', !active);
  }

  function updateEngineButtons() {
    engBtns.forEach((b) => {
      const active = b.dataset.engine === state.engine;
      b.setAttribute('aria-checked', String(active));
      b.classList.toggle('is-active', active);
    });
  }

  function updateAudioUI() {
    btnVoiceCta.setAttribute('aria-pressed', String(state.voiceOn));
    btnVoiceCta.classList.toggle('is-voice-on', state.voiceOn);
    btnVoiceIcon.setAttribute('aria-pressed', String(state.voiceOn));
    elVoiceLbl.textContent = state.voiceOn ? 'Tour ON' : 'Audio Tour';
    icVol.innerHTML = state.voiceOn
      ? '<path d="M2.5 5.8h2.6l3.4-2.8v10L5.1 10.2H2.5a.8.8 0 01-.8-.8V6.6a.8.8 0 01.8-.8z"/><path d="M10.4 5.2a.75.75 0 011.06 0 4 4 0 010 5.6.75.75 0 11-1.06-1.06 2.5 2.5 0 000-3.48.75.75 0 010-1.06z"/><path d="M12.6 3.2a.75.75 0 011.06 0 6.8 6.8 0 010 9.6.75.75 0 11-1.06-1.06 5.3 5.3 0 000-7.48.75.75 0 010-1.06z"/>'
      : '<path d="M2.5 5.8h2.6l3.4-2.8v10L5.1 10.2H2.5a.8.8 0 01-.8-.8V6.6a.8.8 0 01.8-.8z"/><path d="M11 6l3.2 4m0-4L11 10" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>';
  }

  function setSlideCopy(kicker, title, summaryHtml, badgeText) {
    const titleChanged = elLargeText.textContent !== title;
    elKicker.textContent = kicker;
    if (badgeText) elCueBadge.textContent = badgeText;
    if (titleChanged && !state.reducedMotion) {
      elLargeText.classList.add('arks-slide-entering');
      elLargeText.textContent = title;
      requestAnimationFrame(() => elLargeText.classList.remove('arks-slide-entering'));
    } else {
      elLargeText.textContent = title;
    }
    elSummaryText.innerHTML = summaryHtml;
  }

  function setScene(newScene) {
    if (state.scene !== newScene) {
      state.scene = newScene;
      state.sceneAlpha = state.reducedMotion ? 1 : 0.15;
      state.conflictTimer = 0;
      state.undoTimer = 0;
    }
  }

  function selectInteractiveEngine(mode) {
    state.sandboxMode = true;
    state.storyPlaying = false;
    stopStaticSeq();
    stopStudioVoice();
    state.cuePhase = 'silent';
    updatePlayIcon();
    state.engine = mode;
    state.conflictTimer = 0;
    state.undoTimer = 0;
    updateEngineButtons();

    if (mode === 'git') {
      setScene('lock');
      setSlideCopy('COMPARE · STOCK GIT', 'Stock Git slams into index.lock.', '100+ agents pile up on one global <code class="arks-inline-code">.git/index.lock</code> — click Conflict to see full stall.', 'LIVE');
      playFxCallout('git');
    } else if (mode === 'arks') {
      setScene('rails');
      setSlideCopy('COMPARE · ARKS CORE', 'One alias clears lock thrash.', 'Scoped leases, batched writes, sharded refs &amp; shared-index keep agents moving on your same <code class="arks-inline-code">.git</code>.', 'LIVE');
      playFxCallout('arks');
    } else {
      setScene('kinetic');
      setSlideCopy('COMPARE · ARKS KINETIC', 'Dual-plane Kinetic. Instant undo.', '100+ agents build live stacks in <code class="arks-inline-code">.git/arks/kinetic/</code> while clean <code class="arks-inline-code">push --onto</code> feeds pure <code class="arks-inline-code">.git</code>.', 'LIVE');
      playFxCallout('kinetic');
    }
    if (state.reducedMotion) draw();
  }

  function triggerConflict(manual) {
    state.conflictTimer = 3.2;
    if (state.engine === 'kinetic') pushLiveKineticOp(true);
    if (manual) {
      state.sandboxMode = true;
      state.storyPlaying = false;
      stopStaticSeq();
      stopStudioVoice();
      state.cuePhase = 'silent';
      updatePlayIcon();
      playFxCallout('conflict');
      if (state.engine === 'git') {
        setSlideCopy('COMPARE · CONFLICT IN STOCK GIT', 'Whole swarm stalls at 0 ops/s.', 'A merge conflict blocks <code class="arks-inline-code">.git/index.lock</code> across every waiting agent.', 'LIVE');
      } else if (state.engine === 'arks') {
        setSlideCopy('COMPARE · CONFLICT IN ARKS CORE', 'One lease waits. Five stay live.', 'Scoped leases isolate the conflicting lane while other agent lanes keep shipping.', 'LIVE');
      } else {
        setSlideCopy('COMPARE · CONFLICT IN ARKS KINETIC', 'Conflict forked. Zero agents stall.', 'Amber diamond recorded in <code class="arks-inline-code">.git/arks/kinetic/</code> while pure <code class="arks-inline-code">.git</code> keeps streaming <code class="arks-inline-code">fsck ✓</code>.', 'LIVE');
      }
    }
    if (state.reducedMotion) draw();
  }

  function triggerUndo(manual) {
    state.conflictTimer = 0;
    const conflictIdx = state.dagNodes.map((n) => n.conflict).lastIndexOf(true);
    if (conflictIdx >= 0) {
      state.dagNodes[conflictIdx] = { uid: 'k-' + Math.floor(0x1000 + Math.random() * 0xefff).toString(16), conflict: false, color: '#22c55e', age: 0 };
    } else if (state.dagNodes.length > 3) {
      state.dagNodes.pop();
    }
    state.opSeq = Math.max(12, state.opSeq - 1);
    state.opTape.push({ op: state.opSeq, conflict: false });
    if (state.opTape.length > 4) state.opTape.shift();
    state.undoTimer = state.reducedMotion ? 0 : 0.95;

    if (manual) {
      state.sandboxMode = true;
      state.storyPlaying = false;
      stopStaticSeq();
      stopStudioVoice();
      state.cuePhase = 'silent';
      updatePlayIcon();
      playFxCallout('undo');
      setSlideCopy('COMPARE · INSTANT ARKS UNDO', 'Operation journal rewound cleanly.', '<code class="arks-inline-code">arks undo</code> rolled lock-free K-Journal back to <code class="arks-inline-code">op#' + state.opSeq + '</code> in milliseconds.', 'LIVE');
    }
    if (state.reducedMotion) draw();
  }

  // ---------------------------------------------------------------------------
  // Audio-Master Story Sequencer & Modals
  // ---------------------------------------------------------------------------
  function buildTranscript() {
    elTranscript.innerHTML = '';
    CUES.forEach((c) => {
      const li = document.createElement('li');
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'arks-cue-item-btn';
      btn.innerHTML =
        '<div class="arks-cue-item-head">' +
          '<span class="arks-cue-item-num arks-mono">' + String(c.idx + 1).padStart(2, '0') + '</span>' +
          '<span class="arks-cue-item-time arks-mono">[' + fmtTime(c.t) + ']</span>' +
          SLIDES[c.ch].title +
        '</div>' +
        '<div class="arks-cue-item-spoken">“' + c.spoken + '”</div>';
      btn.addEventListener('click', () => {
        closeTranscript();
        enterCue(c.idx, { forceVoice: true, exitSandbox: true });
      }, { signal });
      li.appendChild(btn);
      elTranscript.appendChild(li);
    });
  }

  function openTranscript() { transcriptModal.classList.remove('arks-hidden'); btnTranscriptClose.focus(); }
  function closeTranscript() { transcriptModal.classList.add('arks-hidden'); btnTranscript.focus(); }
  function openQsModal() { if (qsModal) { qsModal.classList.remove('arks-hidden'); if (btnQsClose) btnQsClose.focus(); } }
  function closeQsModal() { if (qsModal) { qsModal.classList.add('arks-hidden'); if (btnStart) btnStart.focus(); } }

  function updateTimelineUI() {
    elTimeReadout.textContent = fmtTime(state.t) + ' / ' + fmtTime(DURATION);
    elTimelineFill.style.width = ((state.t / Math.max(1, DURATION)) * 100).toFixed(2) + '%';
    elTimeline.setAttribute('aria-valuemax', String(Math.round(DURATION)));
    elTimeline.setAttribute('aria-valuenow', String(Math.floor(state.t)));
    updateEqVisual();
  }

  function enterCue(idx, opts) {
    const safeIdx = ((idx % CUES.length) + CUES.length) % CUES.length;
    const cue = CUES[safeIdx];
    const slide = SLIDES[cue.ch];
    if (opts && opts.exitSandbox) state.sandboxMode = false;

    stopStudioVoice();
    const myToken = state.voiceToken;

    state.cueIdx = safeIdx;
    state.slideIdx = cue.ch;
    state.cueElapsed = 0;
    state.gapRemaining = 0;
    state.cue12UndoFired = false;
    state.t = cue.t;

    if (!state.sandboxMode) {
      state.engine = cue.idx === 5 ? 'git' : slide.engine;
      setScene(cue.idx === 5 ? 'lock' : slide.scene);
      updateEngineButtons();
      if (cue.idx === 11) { pushLiveKineticOp(true); state.conflictTimer = 2.6; }
      setSlideCopy(slide.id, slide.title, cue.summary, String(cue.idx + 1).padStart(2, '0') + '/16');
    }

    if (state.voiceOn && (state.storyPlaying || (opts && opts.forceVoice))) {
      decodeAndPlayStoryCue(safeIdx, myToken);
    } else {
      state.cuePhase = 'silent';
    }
    updateTimelineUI();
    if (state.reducedMotion) draw();
  }

  function advanceSequencer(dt) {
    if (!state.storyPlaying) { updateTimelineUI(); return; }
    const cue = CUES[state.cueIdx] || CUES[0];

    if (state.cuePhase === 'decoding') {
      state.cueElapsed = 0;
      state.t = cue.t;
    } else if (state.cuePhase === 'speaking') {
      if (audioCtx && state.voiceActiveDur > 0) {
        state.cueElapsed = Math.max(0, Math.min(state.voiceActiveDur, audioCtx.currentTime - state.voiceStartCtxTime));
      } else {
        state.cueElapsed = Math.min(cue.dur, state.cueElapsed + dt);
      }
      state.t = cue.t + state.cueElapsed;
      if (state.cueIdx === 12 && !state.cue12UndoFired && !state.sandboxMode && state.cueElapsed >= state.voiceActiveDur * 0.55) {
        state.cue12UndoFired = true;
        triggerUndo(false);
      }
    } else if (state.cuePhase === 'gap') {
      state.gapRemaining -= dt;
      state.t = cue.t + cue.dur + (cue.gap - Math.max(0, state.gapRemaining));
      if (state.gapRemaining <= 0) {
        enterCue((state.cueIdx + 1) % CUES.length, { forceVoice: false, exitSandbox: false });
        return;
      }
    } else {
      state.cueElapsed += dt;
      state.t = cue.t + Math.min(cue.dur, state.cueElapsed);
      if (state.cueIdx === 12 && !state.cue12UndoFired && !state.sandboxMode && state.cueElapsed >= cue.dur * 0.55) {
        state.cue12UndoFired = true;
        triggerUndo(false);
      }
      if (state.cueElapsed >= cue.dur) {
        state.cuePhase = 'gap';
        state.gapRemaining = cue.gap;
      }
    }
    updateTimelineUI();
  }

  // ---------------------------------------------------------------------------
  // Concept C Keynote Live 100+ Agent Swarm Graphics Engine (Light + Dark)
  // ---------------------------------------------------------------------------
  let W = 560;
  let H = 360;

  function resizeCanvas() {
    const rect = canvasWrap.getBoundingClientRect();
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    W = Math.max(260, Math.round(rect.width));
    H = Math.max(160, Math.round(rect.height));
    canvas.width = Math.round(W * dpr);
    canvas.height = Math.round(H * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    draw();
  }

  function detectLightMode() {
    const root = document.documentElement;
    const dt = root.getAttribute('data-theme');
    if (dt === 'dark') return false;
    if (dt === 'light') return true;
    if (window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)').matches) return false;
    const bg = getComputedStyle(document.body).backgroundColor || '';
    const m = bg.match(/\d+/g);
    if (m && m.length >= 3) return (0.299 * (+m[0]) + 0.587 * (+m[1]) + 0.114 * (+m[2])) > 140;
    return true;
  }

  function getPalette() {
    const isLight = detectLightMode();
    const cs = getComputedStyle(heroEl);
    const v = (name, fb) => (cs.getPropertyValue(name) || '').trim() || fb;
    if (isLight) {
      return {
        isLight: true,
        surface: '#ffffff',
        surfaceGlass: 'rgba(255, 255, 255, 0.94)',
        surfaceCyan: '#f0f9ff',
        surfaceWarm: '#fffbeb',
        surfaceGreen: '#f0fdf4',
        surfaceRed: '#fef2f2',
        shadow: 'rgba(15, 23, 42, 0.09)',
        shadowStrong: 'rgba(15, 23, 42, 0.13)',
        border: 'rgba(15, 23, 42, 0.10)',
        ribbonBlue: '#38bdf8',
        ribbonBlueSoft: 'rgba(56, 189, 248, 0.28)',
        ribbonRed: '#f43f5e',
        ribbonRedSoft: 'rgba(244, 63, 94, 0.25)',
        ribbonAmber: '#f59e0b',
        ribbonGreen: '#22c55e',
        ribbonGreenSoft: 'rgba(34, 197, 94, 0.28)',
        text: '#0f172a',
        muted: '#64748b',
        primary: v('--arks-primary', '#2563eb'),
        success: v('--arks-success', '#16a34a'),
        warning: v('--arks-warning', '#d97706'),
        error: v('--arks-error', '#dc2626'),
      };
    }
    return {
      isLight: false,
      surface: '#111827',
      surfaceGlass: 'rgba(17, 24, 39, 0.94)',
      surfaceCyan: '#0c1c2e',
      surfaceWarm: '#1c160c',
      surfaceGreen: '#0b1d16',
      surfaceRed: '#200f15',
      shadow: 'rgba(0, 0, 0, 0.42)',
      shadowStrong: 'rgba(0, 0, 0, 0.58)',
      border: 'rgba(148, 163, 184, 0.18)',
      ribbonBlue: '#38bdf8',
      ribbonBlueSoft: 'rgba(56, 189, 248, 0.25)',
      ribbonRed: '#fb7185',
      ribbonRedSoft: 'rgba(251, 113, 133, 0.25)',
      ribbonAmber: '#fbbf24',
      ribbonGreen: '#4ade80',
      ribbonGreenSoft: 'rgba(74, 222, 128, 0.25)',
      text: '#f8fafc',
      muted: '#94a3b8',
      primary: v('--arks-primary', '#38bdf8'),
      success: v('--arks-success', '#4ade80'),
      warning: v('--arks-warning', '#fbbf24'),
      error: v('--arks-error', '#fb7185'),
    };
  }

  function bezierPt(p0, p1, p2, p3, t) {
    const u = 1 - t;
    return {
      x: u * u * u * p0.x + 3 * u * u * t * p1.x + 3 * u * t * t * p2.x + t * t * t * p3.x,
      y: u * u * u * p0.y + 3 * u * u * t * p1.y + 3 * u * t * t * p2.y + t * t * t * p3.y,
    };
  }

  function drawElevatedCard(P, x, y, w, h, r, fill, stroke, strongShadow) {
    ctx.save();
    ctx.shadowColor = strongShadow ? P.shadowStrong : P.shadow;
    ctx.shadowBlur = strongShadow ? 28 : 22;
    ctx.shadowOffsetX = 0;
    ctx.shadowOffsetY = strongShadow ? 12 : 8;
    ctx.fillStyle = fill || P.surface;
    ctx.beginPath();
    ctx.roundRect(x, y, w, h, r || 18);
    ctx.fill();
    ctx.restore();

    ctx.strokeStyle = stroke || P.border;
    ctx.lineWidth = 1.25;
    ctx.beginPath();
    ctx.roundRect(x, y, w, h, r || 18);
    ctx.stroke();
  }

  function drawArksMark(P, x, y, size) {
    const img = P.isLight ? (logoReady ? logoImg : null) : (logoDarkReady ? logoDarkImg : null);
    ctx.save();
    if (img) {
      ctx.drawImage(img, x, y, size, size);
    } else {
      ctx.fillStyle = P.isLight ? '#0f172a' : '#f8fafc';
      ctx.font = 'bold ' + Math.round(size * 0.48) + 'px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText('</>', x + size / 2, y + size * 0.52);
    }
    ctx.restore();
  }

  function drawSessionToken(P, cx, cy, s, sz) {
    const r = sz / 2;
    drawElevatedCard(P, cx - r, cy - r, sz, sz, 9, P.surface, P.border, false);
    ctx.fillStyle = P.isLight ? s.tint : 'rgba(255,255,255,0.06)';
    ctx.beginPath(); ctx.roundRect(cx - r + 3, cy - r + 3, sz - 6, sz - 6, 6); ctx.fill();
    ctx.fillStyle = s.color;
    ctx.font = 'bold ' + Math.round(sz * 0.36) + 'px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.fillText(s.id, cx, cy + 0.5);
    ctx.textBaseline = 'alphabetic';
  }

  function drawGitCard(P, x, y, w, h, statusTxt, statusCol, accentStroke) {
    drawElevatedCard(P, x, y, w, h, 16, P.surface, accentStroke || P.border, true);
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    if (w >= 112) {
      ctx.font = 'bold 14px ui-monospace, SFMono-Regular, Menlo, monospace';
      const leftW = ctx.measureText('.git ').width;
      const rightW = ctx.measureText(statusTxt).width;
      const startX = x + (w - (leftW + rightW)) / 2;
      ctx.textAlign = 'left';
      ctx.fillStyle = P.text;
      ctx.fillText('.git', startX, y + h / 2);
      ctx.fillStyle = statusCol;
      ctx.fillText(statusTxt, startX + leftW, y + h / 2);
    } else {
      ctx.fillStyle = P.text;
      ctx.font = 'bold 13px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.fillText('.git', x + w / 2, y + h * 0.38);
      ctx.fillStyle = statusCol;
      ctx.font = 'bold 11px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.fillText(statusTxt, x + w / 2, y + h * 0.68);
    }
    ctx.textBaseline = 'alphabetic';
  }

  function drawConvergingFlow(P, mode) {
    const compact = W < 420;
    const padX = compact ? 10 : 18;
    const padY = compact ? 14 : 22;
    const hubW = compact ? 92 : 118;
    const hubH = compact ? 54 : 68;
    const hubOverhang = Math.round(hubW * 0.34);
    const gitW = compact ? 76 : 130;
    const gitH = compact ? 62 : 82;
    const linkGap = compact ? 16 : 32;
    const mainW = W - padX * 2 - gitW - linkGap - hubOverhang;
    const mainH = H - padY * 2;
    const mainX = padX;
    const mainY = padY;
    const midY = mainY + mainH / 2;

    drawElevatedCard(P, mainX, mainY, mainW, mainH, 22, P.surface, P.border, false);

    const hubX = mainX + mainW - (hubW - hubOverhang);
    const hubY = midY - hubH / 2;
    const gitX = hubX + hubW + linkGap;

    const blocked = mode === 'lock' && state.conflictTimer > 0;
    const isLock = mode === 'lock';
    const isSurge = mode === 'surge';
    const bridgeCol = isLock ? P.ribbonRed : isSurge ? P.ribbonAmber : P.ribbonBlue;

    ctx.fillStyle = isLock ? P.error : isSurge ? P.warning : P.muted;
    ctx.font = 'bold 10.5px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.textAlign = 'left';
    ctx.fillText(
      isLock ? (blocked ? '100+ AGENTS · 0 ops/s BLOCKED' : '100+ AGENTS · QUEUED ON 1 LOCK') : isSurge ? '100+ AGENTS · SURGING IN' : 'CONCURRENT SESSIONS → .git',
      mainX + 16, mainY + 20
    );

    ctx.strokeStyle = bridgeCol;
    ctx.lineWidth = compact ? 6 : 9;
    ctx.lineCap = 'butt';
    ctx.beginPath(); ctx.moveTo(hubX + hubW, midY); ctx.lineTo(gitX, midY); ctx.stroke();

    if (!blocked) {
      const bp = state.reducedMotion ? 0.5 : (state.clock * (isLock ? 0.25 : 0.9)) % 1;
      ctx.fillStyle = '#ffffff';
      ctx.beginPath(); ctx.arc(hubX + hubW + (gitX - (hubX + hubW)) * bp, midY, compact ? 3 : 4, 0, Math.PI * 2); ctx.fill();
    }

    const n = 6;
    const tokSz = Math.min(compact ? 24 : 30, Math.floor((mainH - 50) / n - 5));
    const tokX = mainX + (compact ? 22 : 34);
    const startX = tokX + tokSz / 2 + 4;
    const topY = mainY + 34 + tokSz / 2;
    const botY = mainY + mainH - 18 - tokSz / 2;

    const curves = [];
    for (let i = 0; i < n; i++) {
      const y = topY + (i / (n - 1)) * (botY - topY);
      const targetY = isLock ? midY : midY + ((i - 2.5) / 2.5) * (hubH * 0.30);
      const c = {
        p0: { x: startX, y },
        p1: { x: startX + (hubX - startX) * 0.50, y },
        p2: { x: startX + (hubX - startX) * 0.58, y: targetY },
        p3: { x: hubX + 4, y: targetY },
      };
      curves.push(c);

      ctx.strokeStyle = isLock ? P.ribbonRedSoft : isSurge ? 'rgba(245, 158, 11, 0.30)' : P.ribbonBlueSoft;
      ctx.lineWidth = compact ? 5 : 7.5;
      ctx.lineCap = 'round';
      ctx.beginPath();
      ctx.moveTo(c.p0.x, c.p0.y);
      ctx.bezierCurveTo(c.p1.x, c.p1.y, c.p2.x, c.p2.y, c.p3.x, c.p3.y);
      ctx.stroke();
    }

    const activeSwarm = isLock || isSurge ? SWARM_COUNT : 18;
    for (let k = 0; k < activeSwarm; k++) {
      const d = swarmDots[k];
      const c = curves[d.lane];
      let prog;
      if (isLock) {
        const slot = (k % 8) / 8;
        const jitter = state.reducedMotion ? 0 : Math.sin(state.clock * 7 + k * 1.1) * 0.035;
        prog = Math.max(0.14, Math.min(0.88, 0.84 - slot * 0.52 + jitter));
      } else if (state.reducedMotion) {
        prog = (0.12 + k * 0.07) % 0.92;
      } else {
        prog = (state.clock * d.speed * (isSurge ? 1.55 : 0.95) + d.phase) % 1;
      }
      const pt = bezierPt(c.p0, c.p1, c.p2, c.p3, prog);
      const oy = isLock ? d.jitter * 0.55 : d.jitter * 0.25;
      ctx.fillStyle = d.color;
      ctx.beginPath(); ctx.arc(pt.x, pt.y + oy, compact ? 2.8 : 3.4, 0, Math.PI * 2); ctx.fill();
      ctx.strokeStyle = P.surface; ctx.lineWidth = 1; ctx.stroke();
    }

    for (let i = 0; i < n; i++) {
      const y = topY + (i / (n - 1)) * (botY - topY);
      drawSessionToken(P, tokX, y, SESSIONS[i], tokSz);
    }

    if (isLock) {
      drawElevatedCard(P, hubX, hubY, hubW, hubH, 14, P.surfaceRed, P.error, true);
      ctx.fillStyle = P.error;
      ctx.font = 'bold ' + (compact ? 10 : 11.5) + 'px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.textAlign = 'center';
      ctx.fillText('🔒 index.lock', hubX + hubW / 2, midY - 4);
      ctx.font = 'bold 9.5px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.fillText(blocked ? '⛔ BLOCKED' : 'File exists', hubX + hubW / 2, midY + 13);
    } else {
      drawElevatedCard(P, hubX, hubY, hubW, hubH, 16, P.surfaceGlass, P.border, true);
      const mSz = compact ? 24 : 30;
      drawArksMark(P, hubX + (compact ? 12 : 16), midY - mSz / 2, mSz);
      ctx.fillStyle = P.text;
      ctx.font = 'bold ' + (compact ? 14 : 17) + 'px system-ui, -apple-system, sans-serif';
      ctx.textAlign = 'left';
      ctx.textBaseline = 'middle';
      ctx.fillText('arks', hubX + (compact ? 42 : 54), midY + 1);
      ctx.textBaseline = 'alphabetic';
    }

    const gitStatus = blocked ? '0 ops/s' : isLock ? 'stalled' : isSurge ? '100+ ws' : 'fsck ✓';
    const gitCol = isLock ? P.error : isSurge ? P.warning : P.success;
    drawGitCard(P, gitX, midY - gitH / 2, gitW, gitH, gitStatus, gitCol, isLock ? P.error : P.border);
  }

  function drawParallelLeasesScene(P) {
    const compact = W < 420;
    const padX = compact ? 10 : 18;
    const padY = compact ? 14 : 22;
    const gitW = compact ? 76 : 126;
    const gitH = compact ? 104 : 138;
    const linkGap = compact ? 16 : 26;
    const mainW = W - padX * 2 - gitW - linkGap;
    const mainH = H - padY * 2;
    const mainX = padX;
    const mainY = padY;
    const gitX = mainX + mainW + linkGap;
    const midY = mainY + mainH / 2;

    drawElevatedCard(P, mainX, mainY, mainW, mainH, 22, P.surface, P.border, false);

    const n = 6;
    const tokSz = Math.min(compact ? 24 : 30, Math.floor((mainH - 52) / n - 6));
    const tokX = mainX + (compact ? 22 : 34);
    const startX = tokX + tokSz / 2 + 4;
    const topY = mainY + 38 + tokSz / 2;
    const botY = mainY + mainH - 18 - tokSz / 2;

    const leaseW = compact ? 74 : 114;
    const leaseX = Math.round(startX + (mainX + mainW - startX - leaseW) * 0.56);
    const leaseY = topY - tokSz / 2 - 6;
    const leaseH = botY - topY + tokSz + 12;

    ctx.fillStyle = P.primary;
    ctx.font = 'bold 10.5px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.textAlign = 'left';
    ctx.fillText(compact ? 'ARKS CORE · SCOPED LEASES' : 'ARKS CORE · SCOPED LEASES & SHARED-INDEX', mainX + 16, mainY + 22);

    drawElevatedCard(P, leaseX, leaseY, leaseW, leaseH, 14, P.surfaceCyan, P.primary, false);

    const pausedIdx = state.conflictTimer > 0 ? 2 : -1;
    const laneYs = [];
    const gitPortYs = [];
    const endStraightX = mainX + mainW;

    for (let i = 0; i < n; i++) {
      const y = topY + (i / (n - 1)) * (botY - topY);
      const gitPortY = midY - gitH * 0.34 + (i / (n - 1)) * (gitH * 0.68);
      laneYs.push(y);
      gitPortYs.push(gitPortY);
      const isPaused = i === pausedIdx;

      ctx.strokeStyle = isPaused ? 'rgba(245, 158, 11, 0.45)' : P.ribbonBlueSoft;
      ctx.lineWidth = compact ? 5 : 7;
      ctx.lineCap = 'round';
      ctx.beginPath();
      ctx.moveTo(startX, y);
      ctx.lineTo(endStraightX, y);
      ctx.bezierCurveTo(endStraightX + linkGap * 0.45, y, gitX - linkGap * 0.45, gitPortY, gitX, gitPortY);
      ctx.stroke();
    }

    const totalSpan = gitX - startX;
    const split = (endStraightX - startX) / totalSpan;
    for (let k = 0; k < 42; k++) {
      const d = swarmDots[k];
      const i = d.lane;
      const y = laneYs[i];
      const gitPortY = gitPortYs[i];
      const isPaused = i === pausedIdx;
      let prog;
      if (isPaused) {
        prog = 0.16 + ((k % 4) / 4) * 0.24;
      } else if (state.reducedMotion) {
        prog = (0.14 + k * 0.08) % 0.92;
      } else {
        prog = (state.clock * (d.speed * 1.35) + d.phase) % 1;
      }
      let px;
      let py;
      if (prog <= split) {
        px = startX + (prog / split) * (endStraightX - startX);
        py = y;
      } else {
        const t2 = (prog - split) / (1 - split);
        const pt = bezierPt({ x: endStraightX, y }, { x: endStraightX + linkGap * 0.45, y }, { x: gitX - linkGap * 0.45, y: gitPortY }, { x: gitX, y: gitPortY }, t2);
        px = pt.x; py = pt.y;
      }
      ctx.fillStyle = isPaused ? P.warning : d.color;
      ctx.beginPath(); ctx.arc(px, py, compact ? 2.8 : 3.4, 0, Math.PI * 2); ctx.fill();
      ctx.strokeStyle = P.surface; ctx.lineWidth = 1; ctx.stroke();
    }

    for (let i = 0; i < n; i++) {
      const y = laneYs[i];
      const isPaused = i === pausedIdx;
      const gx = leaseX + leaseW / 2;
      ctx.fillStyle = P.surface;
      ctx.strokeStyle = isPaused ? P.warning : P.success;
      ctx.lineWidth = 1.5;
      ctx.beginPath(); ctx.arc(gx, y, compact ? 7.5 : 9, 0, Math.PI * 2); ctx.fill(); ctx.stroke();
      ctx.fillStyle = isPaused ? P.warning : P.success;
      ctx.font = 'bold 9.5px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';
      ctx.fillText(isPaused ? '⏸' : '✓', gx, y + 0.5);
      ctx.textBaseline = 'alphabetic';
      drawSessionToken(P, tokX, y, SESSIONS[i], tokSz);
    }

    drawGitCard(P, gitX, midY - gitH / 2, gitW, gitH, 'fsck ✓', P.success, P.primary);
  }

  function drawNativeScene(P) {
    const compact = W < 420;
    const padX = compact ? 14 : 24;
    const cardW = Math.min(192, Math.round((W - padX * 2 - 44) / 2));
    const cardH = Math.min(168, H - 52);
    const y = (H - cardH) / 2;
    const lx = padX;
    const rx = W - padX - cardW;
    const cy = y + cardH / 2;

    ctx.strokeStyle = P.ribbonBlue;
    ctx.lineWidth = compact ? 6 : 9;
    ctx.beginPath(); ctx.moveTo(lx + cardW, cy); ctx.lineTo(rx, cy); ctx.stroke();
    const prog = state.reducedMotion ? 0.5 : (state.clock * 0.7) % 1;
    ctx.fillStyle = '#ffffff';
    ctx.beginPath(); ctx.arc(lx + cardW + (rx - lx - cardW) * prog, cy, 4.5, 0, Math.PI * 2); ctx.fill();

    drawElevatedCard(P, lx, y, cardW, cardH, 20, P.surface, P.border, true);
    const mSz = 38;
    drawArksMark(P, lx + (cardW - mSz) / 2, y + 18, mSz);
    ctx.fillStyle = P.text;
    ctx.font = 'bold 16px system-ui, -apple-system, sans-serif';
    ctx.textAlign = 'center';
    ctx.fillText('arks', lx + cardW / 2, y + 76);
    ctx.fillStyle = P.muted;
    ctx.font = '11px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.fillText('185 core · 171 hub cmds', lx + cardW / 2, y + 100);
    ctx.fillText('0 external spawns', lx + cardW / 2, y + 118);
    ctx.fillStyle = P.primary;
    ctx.font = 'bold 10.5px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.fillText('SINGLE RUST BINARY', lx + cardW / 2, y + cardH - 18);

    drawElevatedCard(P, rx, y, cardW, cardH, 20, P.surface, P.border, true);
    ctx.fillStyle = P.text;
    ctx.font = 'bold 18px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.textAlign = 'center';
    ctx.fillText('.git', rx + cardW / 2, y + 48);
    ctx.fillStyle = P.success;
    ctx.font = 'bold 13px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.fillText('git fsck ✓', rx + cardW / 2, y + 74);
    ctx.fillStyle = P.muted;
    ctx.font = '11px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.fillText('objects · packs · refs', rx + cardW / 2, y + 104);
    ctx.fillText('reftables · LFS · sign', rx + cardW / 2, y + 122);
  }

  function drawKineticScene(P) {
    const compact = W < 420;
    const padX = compact ? 10 : 20;
    const padY = compact ? 10 : 18;
    const cardW = W - padX * 2;
    const gap = 30;
    const topH = Math.round((H - padY * 2 - gap) * 0.58);
    const botH = H - padY * 2 - gap - topH;
    const topY = padY;
    const botY = topY + topH + gap;

    drawElevatedCard(P, padX, topY, cardW, topH, 20, P.surfaceWarm, P.warning, true);

    ctx.fillStyle = P.warning;
    ctx.font = 'bold 10.5px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.textAlign = 'left';
    ctx.fillText(compact ? '◈ ARKS KINETIC' : '◈ ARKS KINETIC · LIVE 100+ AGENT GRAPH', padX + 14, topY + 21);

    const opsToShow = compact ? state.opTape.slice(-3) : state.opTape;
    const pillW = 36;
    const pillGap = 4;
    const tapeTotalW = opsToShow.length * pillW + (opsToShow.length - 1) * pillGap;
    const tapeStartX = padX + cardW - tapeTotalW - 12;
    opsToShow.forEach((op, idx) => {
      const ox = tapeStartX + idx * (pillW + pillGap);
      const isHead = idx === opsToShow.length - 1;
      ctx.fillStyle = op.conflict ? (P.isLight ? '#fef3c7' : 'rgba(251,191,36,0.2)') : isHead ? (P.isLight ? '#e0f2fe' : 'rgba(56,189,248,0.22)') : P.surface;
      ctx.strokeStyle = op.conflict ? P.warning : isHead ? P.primary : P.border;
      ctx.lineWidth = 1.1;
      ctx.beginPath(); ctx.roundRect(ox, topY + 8, pillW, 19, 99); ctx.fill(); ctx.stroke();
      ctx.fillStyle = op.conflict ? P.warning : isHead ? P.primary : P.muted;
      ctx.font = 'bold 9.5px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.textAlign = 'center';
      ctx.fillText('#' + op.op, ox + pillW / 2, topY + 20.5);
    });

    const swarmW = compact ? 60 : 84;
    const swarmX = padX + 12;
    const bodyTop = topY + 34;
    const bodyH = topH - 44;
    const yMain = bodyTop + Math.round(bodyH * 0.68);
    const yFork = bodyTop + Math.round(bodyH * 0.28);

    ctx.fillStyle = P.surface;
    ctx.strokeStyle = P.border;
    ctx.lineWidth = 1;
    ctx.beginPath(); ctx.roundRect(swarmX, bodyTop + 4, swarmW, bodyH - 8, 12); ctx.fill(); ctx.stroke();

    const cols = compact ? 4 : 6;
    const rows = 4;
    const cellX = (swarmW - 14) / (cols - 1);
    const cellY = (bodyH - 36) / (rows - 1);
    for (let r = 0; r < rows; r++) {
      for (let c = 0; c < cols; c++) {
        const idx = r * cols + c;
        const pulse = state.reducedMotion ? 0.85 : 0.45 + 0.55 * Math.sin(state.clock * 5.5 + idx * 0.9);
        ctx.fillStyle = SWARM_COLORS[idx % SWARM_COLORS.length];
        ctx.globalAlpha = pulse;
        ctx.beginPath(); ctx.arc(swarmX + 7 + c * cellX, bodyTop + 14 + r * cellY, 2.3, 0, Math.PI * 2); ctx.fill();
      }
    }
    ctx.globalAlpha = 1;
    ctx.fillStyle = P.muted;
    ctx.font = 'bold ' + (compact ? '8.5px' : '9px') + ' ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.textAlign = 'center';
    ctx.fillText(compact ? '100+ agt' : '100+ agents', swarmX + swarmW / 2, bodyTop + bodyH - 10);

    const gx0 = swarmX + swarmW + (compact ? 22 : 34);
    const gx1 = padX + cardW - (compact ? 26 : 36);
    const flowStartX = swarmX + swarmW;

    for (let k = 0; k < 16; k++) {
      const d = swarmDots[k];
      const prog = state.reducedMotion ? ((0.18 + k * 0.12) % 0.9) : ((state.clock * (d.speed * 1.45) + d.phase) % 1);
      const startY = bodyTop + 14 + (k % 4) * ((bodyH - 32) / 3);
      const endY = d.isConflict ? yFork : yMain;
      const p0 = { x: flowStartX, y: startY };
      const p1 = { x: flowStartX + (gx0 - flowStartX) * 0.5, y: startY };
      const p2 = { x: flowStartX + (gx0 - flowStartX) * 0.5, y: endY };
      const p3 = { x: gx0, y: endY };
      const pt = bezierPt(p0, p1, p2, p3, prog);
      if (d.isConflict) {
        ctx.save();
        ctx.translate(pt.x, pt.y); ctx.rotate(Math.PI / 4);
        ctx.fillStyle = P.warning; ctx.fillRect(-3.2, -3.2, 6.4, 6.4);
        ctx.restore();
      } else {
        ctx.fillStyle = d.color;
        ctx.beginPath(); ctx.arc(pt.x, pt.y, 2.8, 0, Math.PI * 2); ctx.fill();
      }
    }

    const nodes = compact ? state.dagNodes.slice(-4) : state.dagNodes;
    const stepX = (gx1 - gx0) / Math.max(1, nodes.length - 1);
    const scrollShift = state.reducedMotion ? 0 : state.dagScroll * stepX * 0.35;
    const pts = nodes.map((nd, i) => ({
      x: Math.max(gx0, gx0 + i * stepX + scrollShift),
      y: nd.conflict ? yFork : yMain,
      nd,
    }));

    ctx.strokeStyle = 'rgba(34, 197, 94, 0.35)';
    ctx.lineWidth = 2;
    ctx.setLineDash([4, 4]);
    ctx.beginPath(); ctx.moveTo(gx0, yMain); ctx.lineTo(gx1, yMain); ctx.stroke();
    ctx.setLineDash([]);

    ctx.lineWidth = 2.8;
    ctx.lineCap = 'round';
    for (let i = 1; i < pts.length; i++) {
      const a = pts[i - 1];
      const b = pts[i];
      ctx.strokeStyle = b.nd.conflict || a.nd.conflict ? P.warning : P.ribbonAmber;
      ctx.beginPath();
      ctx.moveTo(a.x, a.y);
      ctx.bezierCurveTo((a.x + b.x) / 2, a.y, (a.x + b.x) / 2, b.y, b.x, b.y);
      ctx.stroke();
    }

    pts.forEach((pt, i) => {
      if (pt.nd.age < 1 && !state.reducedMotion) {
        ctx.save();
        ctx.strokeStyle = pt.nd.conflict ? P.warning : pt.nd.color;
        ctx.globalAlpha = (1 - pt.nd.age) * 0.7;
        ctx.lineWidth = 2;
        ctx.beginPath(); ctx.arc(pt.x, pt.y, 7 + pt.nd.age * 12, 0, Math.PI * 2); ctx.stroke();
        ctx.restore();
      }
      if (pt.nd.conflict) {
        ctx.save();
        ctx.translate(pt.x, pt.y); ctx.rotate(Math.PI / 4);
        ctx.fillStyle = P.warning; ctx.fillRect(-7.5, -7.5, 15, 15);
        ctx.strokeStyle = P.surface; ctx.lineWidth = 1.8; ctx.strokeRect(-7.5, -7.5, 15, 15);
        ctx.restore();
        ctx.fillStyle = P.warning;
        ctx.font = 'bold 9px ui-monospace, SFMono-Regular, Menlo, monospace';
        ctx.textAlign = 'center';
        ctx.fillText('isolated', Math.min(padX + cardW - 30, pt.x), pt.y - 13);
      } else {
        ctx.fillStyle = pt.nd.color;
        ctx.beginPath(); ctx.arc(pt.x, pt.y, i === pts.length - 1 ? 7 : 5.8, 0, Math.PI * 2); ctx.fill();
        ctx.strokeStyle = P.surface; ctx.lineWidth = 1.8; ctx.stroke();
        if (i === pts.length - 1) {
          ctx.fillStyle = P.muted;
          ctx.font = 'bold 9.5px ui-monospace, SFMono-Regular, Menlo, monospace';
          ctx.textAlign = 'center';
          ctx.fillText(pt.nd.uid, Math.min(padX + cardW - 26, pt.x), pt.y + 16);
        }
      }
    });

    if (state.undoTimer > 0 && !state.reducedMotion) {
      const p = 1 - state.undoTimer / 0.95;
      const ux = padX + cardW * (1 - p);
      ctx.save();
      ctx.beginPath(); ctx.roundRect(padX, topY, cardW, topH, 20); ctx.clip();
      ctx.fillStyle = P.primary;
      ctx.globalAlpha = 0.18 * (1 - p);
      ctx.fillRect(ux - 28, topY, 56, topH);
      ctx.globalAlpha = 0.85;
      ctx.fillRect(ux - 1.5, topY, 3, topH);
      ctx.restore();
    }

    const midGap = topY + topH + gap / 2;
    const ax = padX + cardW - 42;
    ctx.strokeStyle = P.border;
    ctx.lineWidth = 1.5;
    ctx.setLineDash([5, 5]);
    ctx.beginPath(); ctx.moveTo(padX + 14, midGap); ctx.lineTo(ax - (compact ? 94 : 112), midGap); ctx.stroke();
    ctx.setLineDash([]);

    ctx.fillStyle = P.success;
    ctx.font = 'bold 10px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.textAlign = 'right';
    ctx.fillText('push --onto', ax - 12, midGap + 3.5);

    ctx.strokeStyle = P.success;
    ctx.lineWidth = 2.5;
    ctx.beginPath(); ctx.moveTo(ax, topY + topH + 2); ctx.lineTo(ax, botY - 5); ctx.stroke();
    ctx.fillStyle = P.success;
    ctx.beginPath(); ctx.moveTo(ax - 5, botY - 10); ctx.lineTo(ax + 5, botY - 10); ctx.lineTo(ax, botY - 2); ctx.closePath(); ctx.fill();

    const drops = state.reducedMotion ? [0.5] : state.dropPulses;
    drops.forEach((dp) => {
      ctx.fillStyle = '#ffffff';
      ctx.beginPath(); ctx.arc(ax, topY + topH + 3 + (gap - 11) * dp, 3.4, 0, Math.PI * 2); ctx.fill();
      ctx.strokeStyle = P.success; ctx.lineWidth = 1.6; ctx.stroke();
    });

    drawElevatedCard(P, padX, botY, cardW, botH, 20, P.surfaceGreen, P.success, false);
    ctx.fillStyle = P.text;
    ctx.font = 'bold 11.5px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.textAlign = 'left';
    ctx.fillText('.git', padX + 14, botY + 22);
    ctx.fillStyle = P.success;
    ctx.fillText(compact ? 'fsck --strict ✓ · 0 stalls' : 'git fsck --strict ✓ · 0 tree leaks · 0 stalls', padX + 48, botY + 22);

    ctx.fillStyle = P.muted;
    ctx.font = 'bold 10px ui-monospace, SFMono-Regular, Menlo, monospace';
    ctx.textAlign = 'right';
    ctx.fillText(state.committedCount + ' landed', padX + cardW - 14, botY + 22);

    const sL = padX + 16;
    const mergeX = padX + Math.round(cardW * 0.56);
    const chainEndX = ax;
    const midBotY = botY + 36 + (botH - 46) / 2;

    for (let i = 0; i < 3; i++) {
      const sy = botY + 36 + ((i + 0.5) / 3) * (botH - 46);
      const p0 = { x: sL, y: sy };
      const p1 = { x: sL + (mergeX - sL) * 0.55, y: sy };
      const p2 = { x: sL + (mergeX - sL) * 0.72, y: midBotY };
      const p3 = { x: mergeX, y: midBotY };
      ctx.strokeStyle = P.ribbonGreenSoft;
      ctx.lineWidth = compact ? 4 : 5.5;
      ctx.lineCap = 'round';
      ctx.beginPath(); ctx.moveTo(p0.x, p0.y); ctx.bezierCurveTo(p1.x, p1.y, p2.x, p2.y, p3.x, p3.y); ctx.stroke();

      for (let m = 0; m < 4; m++) {
        const prog = state.reducedMotion ? (0.2 + m * 0.22) : ((state.clock * (0.68 + i * 0.08) + i * 0.21 + m * 0.25) % 1);
        const pt = bezierPt(p0, p1, p2, p3, prog);
        ctx.fillStyle = SWARM_COLORS[(i * 2 + m) % SWARM_COLORS.length];
        ctx.beginPath(); ctx.arc(pt.x, pt.y, 2.9, 0, Math.PI * 2); ctx.fill();
      }
    }

    ctx.strokeStyle = P.ribbonGreen;
    ctx.lineWidth = 3;
    ctx.beginPath(); ctx.moveTo(mergeX, midBotY); ctx.lineTo(chainEndX, midBotY); ctx.stroke();
    const chN = state.gitHeadColors.length;
    for (let i = 0; i < chN; i++) {
      const cx = mergeX + (i / (chN - 1)) * (chainEndX - mergeX);
      const isHead = i === chN - 1;
      if (isHead && state.headRipple > 0 && !state.reducedMotion) {
        ctx.save();
        ctx.strokeStyle = P.success;
        ctx.globalAlpha = state.headRipple * 0.75;
        ctx.lineWidth = 2;
        ctx.beginPath(); ctx.arc(cx, midBotY, 7 + (1 - state.headRipple) * 14, 0, Math.PI * 2); ctx.stroke();
        ctx.restore();
      }
      ctx.fillStyle = state.gitHeadColors[i];
      ctx.beginPath(); ctx.arc(cx, midBotY, isHead ? 7 : 5, 0, Math.PI * 2); ctx.fill();
      ctx.strokeStyle = P.surface; ctx.lineWidth = 1.8; ctx.stroke();
    }
  }

  function drawTiersScene(P) {
    const compact = W < 420;
    const padX = compact ? 12 : 24;
    const padY = compact ? 16 : 24;
    const cardW = W - padX * 2;
    const gap = 14;
    const cardH = Math.min(86, Math.floor((H - padY * 2 - gap * 2) / 3));
    const totalH = cardH * 3 + gap * 2;
    const startY = Math.round((H - totalH) / 2);

    const tiers = [
      { tag: 'ARKS CORE · HUB · SERVE · UI', desc: compact ? 'git/gh · arks serve · arks ui' : 'Drop-in git & gh · Arks Serve (HTTP/SSH/TLS) · Zero-Node ui', badge: '185 cmds', col: P.primary },
      { tag: 'ARKS KINETIC (OPT-IN)',        desc: compact ? '100+ ws · K-DAG · 64p undo' : '100+ agent workspaces · Dual-plane K-DAG · 64-proc undo', badge: 'opt-in',   col: P.warning },
      { tag: 'STANDARD .GIT STORE',          desc: compact ? 'Objects · Packs · Reftables · LFS' : 'Pure filesystem .git objects, packs, reftables, LFS & sign', badge: '0 CVEs',   col: P.success },
    ];

    tiers.forEach((tr, i) => {
      const y = startY + i * (cardH + gap);
      if (i > 0) {
        const cx = padX + cardW / 2;
        ctx.strokeStyle = P.border;
        ctx.lineWidth = 2;
        ctx.beginPath(); ctx.moveTo(cx, y - gap); ctx.lineTo(cx, y); ctx.stroke();
      }
      drawElevatedCard(P, padX, y, cardW, cardH, 16, P.surface, P.border, false);
      ctx.fillStyle = tr.col;
      ctx.beginPath(); ctx.roundRect(padX, y + 12, 4, cardH - 24, 99); ctx.fill();

      ctx.fillStyle = tr.col;
      ctx.font = 'bold 11px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.textAlign = 'left';
      ctx.fillText(tr.tag, padX + 18, y + Math.round(cardH * 0.40));

      ctx.fillStyle = P.text;
      ctx.font = (compact ? '12px' : '13px') + ' system-ui, -apple-system, sans-serif';
      ctx.fillText(tr.desc, padX + 18, y + Math.round(cardH * 0.72));

      const bw = compact ? 70 : 80;
      ctx.fillStyle = P.isLight ? '#f8fafc' : '#0b1220';
      ctx.strokeStyle = tr.col;
      ctx.lineWidth = 1.2;
      ctx.beginPath(); ctx.roundRect(padX + cardW - bw - 14, y + (cardH - 24) / 2, bw, 24, 99); ctx.fill(); ctx.stroke();
      ctx.fillStyle = tr.col;
      ctx.font = 'bold 10.5px ui-monospace, SFMono-Regular, Menlo, monospace';
      ctx.textAlign = 'center';
      ctx.fillText(tr.badge, padX + cardW - bw / 2 - 14, y + cardH / 2 + 4);
    });
  }

  function update(dt) {
    advanceSequencer(dt);
    state.clock += dt;
    if (state.sceneAlpha < 1) state.sceneAlpha = Math.min(1, state.sceneAlpha + dt * 5);
    if (state.conflictTimer > 0) state.conflictTimer = Math.max(0, state.conflictTimer - dt);
    if (state.undoTimer > 0) state.undoTimer = Math.max(0, state.undoTimer - dt);
    if (state.dagScroll > 0) state.dagScroll = Math.max(0, state.dagScroll - dt * 3.2);
    if (state.headRipple > 0) state.headRipple = Math.max(0, state.headRipple - dt * 1.8);
    state.dagNodes.forEach((nd) => { if (nd.age < 1) nd.age = Math.min(1, nd.age + dt * 2.4); });

    if (state.scene === 'kinetic') {
      state.kineticStepTimer += dt;
      if (state.kineticStepTimer >= 1.15) {
        state.kineticStepTimer = 0;
        pushLiveKineticOp(state.opSeq % 4 === 1);
      }
      for (let i = state.dropPulses.length - 1; i >= 0; i--) {
        state.dropPulses[i] += dt * 1.35;
        if (state.dropPulses[i] >= 1) {
          state.dropPulses.splice(i, 1);
          state.headRipple = 1;
        }
      }
      if (state.dropPulses.length === 0) state.dropPulses.push(0.05);
    }
  }

  function draw() {
    ctx.clearRect(0, 0, W, H);
    const P = getPalette();
    ctx.save();
    ctx.globalAlpha = state.sceneAlpha;
    if (state.scene === 'fleet') drawConvergingFlow(P, 'fleet');
    else if (state.scene === 'native') drawNativeScene(P);
    else if (state.scene === 'surge') drawConvergingFlow(P, 'surge');
    else if (state.scene === 'lock') drawConvergingFlow(P, 'lock');
    else if (state.scene === 'rails') drawParallelLeasesScene(P);
    else if (state.scene === 'kinetic') drawKineticScene(P);
    else drawTiersScene(P);
    ctx.restore();
  }

  // ---------------------------------------------------------------------------
  // Zero-Leak Scheduler (60fps Canvas Loop vs. 0fps Static Slide Sequencer)
  // ---------------------------------------------------------------------------
  function shouldRunCanvas() { return !state.reducedMotion && state.inViewport && state.tabVisible; }
  function shouldRunStaticSeq() { return state.reducedMotion && state.storyPlaying && state.inViewport && state.tabVisible; }

  function stopStaticSeq() {
    if (state.staticTimer) { clearInterval(state.staticTimer); state.staticTimer = 0; }
  }
  function startStaticSeq() {
    if (!shouldRunStaticSeq() || state.staticTimer) return;
    state.staticLast = performance.now();
    state.staticTimer = setInterval(() => {
      if (!shouldRunStaticSeq()) { stopStaticSeq(); return; }
      const now = performance.now();
      const dt = Math.min(0.5, Math.max(0.01, (now - state.staticLast) / 1000));
      state.staticLast = now;
      advanceSequencer(dt);
    }, 200);
  }

  function stopLoop() {
    if (state.rafId) { cancelAnimationFrame(state.rafId); state.rafId = 0; }
    stopStaticSeq();
  }
  function startLoop() {
    if (shouldRunCanvas()) {
      stopStaticSeq();
      if (!state.rafId) {
        state.lastFrame = performance.now();
        state.rafId = requestAnimationFrame(tick);
      }
    } else {
      if (state.rafId) { cancelAnimationFrame(state.rafId); state.rafId = 0; }
      if (shouldRunStaticSeq()) startStaticSeq();
      else stopStaticSeq();
    }
  }
  function tick(now) {
    state.rafId = 0;
    if (!shouldRunCanvas()) { startLoop(); return; }
    const dt = Math.min(0.05, Math.max(0.001, (now - state.lastFrame) / 1000));
    state.lastFrame = now;
    update(dt);
    draw();
    state.rafId = requestAnimationFrame(tick);
  }

  function setReducedMotion(on) {
    state.reducedMotion = on;
    btnMotion.setAttribute('aria-pressed', String(on));
    btnMotion.classList.toggle('is-reduced', on);
    if (on) {
      state.sceneAlpha = 1;
      startLoop();
      draw();
      announce('Reduced motion enabled. Canvas paused at 0fps; slides continue advancing.');
    } else {
      startLoop();
      announce('Smooth motion enabled.');
    }
    updatePlayIcon();
    updateEqVisual();
  }

  function toggleVoice() {
    state.voiceOn = !state.voiceOn;
    if (state.voiceOn) {
      ensureAudio();
      updateAudioUI();
      enterCue(state.cueIdx, { forceVoice: true, exitSandbox: false });
    } else {
      stopStudioVoice();
      state.cuePhase = 'silent';
      updateAudioUI();
    }
  }

  // ---------------------------------------------------------------------------
  // Observers & Event Bindings (AbortController + pagehide Zero-Leak Cleanup)
  // ---------------------------------------------------------------------------
  let io = null;
  if ('IntersectionObserver' in window) {
    io = new IntersectionObserver((entries) => {
      state.inViewport = Boolean(entries[0] && entries[0].isIntersecting);
      if (state.inViewport) {
        startLoop();
        if (state.storyPlaying && state.voiceOn && !state.voiceSpeaking) enterCue(state.cueIdx, { forceVoice: true, exitSandbox: false });
      } else {
        stopLoop();
        stopStudioVoice();
        if (state.cuePhase === 'speaking' || state.cuePhase === 'decoding') state.cuePhase = 'silent';
      }
    }, { threshold: 0.05 });
    io.observe(heroEl);
  }

  // Instant canvas redraw when jekyll-theme-modootoday toggles data-theme or OS scheme changes
  let mo = null;
  if ('MutationObserver' in window) {
    mo = new MutationObserver(() => draw());
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme', 'class'] });
  }
  const colorMql = window.matchMedia && window.matchMedia('(prefers-color-scheme: dark)');
  if (colorMql && colorMql.addEventListener) {
    colorMql.addEventListener('change', draw, { signal });
  }

  document.addEventListener('visibilitychange', () => {
    state.tabVisible = !document.hidden;
    if (state.tabVisible) {
      startLoop();
      if (state.storyPlaying && state.voiceOn && !state.voiceSpeaking) enterCue(state.cueIdx, { forceVoice: true, exitSandbox: false });
    } else {
      stopLoop();
      stopStudioVoice();
      if (state.cuePhase === 'speaking' || state.cuePhase === 'decoding') state.cuePhase = 'silent';
    }
  }, { signal });

  btnPlay.addEventListener('click', () => {
    state.storyPlaying = !state.storyPlaying;
    updatePlayIcon();
    if (!state.storyPlaying) {
      stopStaticSeq();
      stopStudioVoice();
      if (state.cuePhase === 'speaking' || state.cuePhase === 'decoding') state.cuePhase = 'silent';
    } else {
      enterCue(state.cueIdx, { forceVoice: true, exitSandbox: true });
      startLoop();
    }
    updateEqVisual();
  }, { signal });

  btnPrev.addEventListener('click', () => {
    const target = (state.slideIdx - 1 + SLIDES.length) % SLIDES.length;
    enterCue(SLIDES[target].firstCue || 0, { forceVoice: true, exitSandbox: true });
  }, { signal });

  btnNext.addEventListener('click', () => {
    const target = (state.slideIdx + 1) % SLIDES.length;
    enterCue(SLIDES[target].firstCue || 0, { forceVoice: true, exitSandbox: true });
  }, { signal });

  btnVoiceCta.addEventListener('click', toggleVoice, { signal });
  btnVoiceIcon.addEventListener('click', toggleVoice, { signal });
  btnMotion.addEventListener('click', () => setReducedMotion(!state.reducedMotion), { signal });
  btnTranscript.addEventListener('click', openTranscript, { signal });
  btnTranscriptClose.addEventListener('click', closeTranscript, { signal });
  transcriptModal.addEventListener('click', (e) => { if (e.target === transcriptModal) closeTranscript(); }, { signal });

  if (btnStart && qsModal) {
    btnStart.addEventListener('click', (e) => {
      e.preventDefault();
      openQsModal();
    }, { signal });
  }
  if (btnQsClose) btnQsClose.addEventListener('click', closeQsModal, { signal });
  if (qsModal) {
    qsModal.addEventListener('click', (e) => { if (e.target === qsModal) closeQsModal(); }, { signal });
    qsModal.querySelectorAll('.arks-qs-copy').forEach((btn) => {
      btn.addEventListener('click', () => {
        const cmd = btn.getAttribute('data-cmd') || '';
        if (navigator.clipboard && cmd) navigator.clipboard.writeText(cmd).catch(() => {});
        const orig = btn.textContent;
        btn.textContent = 'Copied ✓';
        schedule(() => { btn.textContent = orig; }, 1600);
      }, { signal });
    });
  }

  engBtns.forEach((b) => b.addEventListener('click', () => selectInteractiveEngine(b.dataset.engine), { signal }));
  const btnConflict = document.getElementById('arks-btn-conflict');
  const btnUndo = document.getElementById('arks-btn-undo');
  if (btnConflict) btnConflict.addEventListener('click', () => triggerConflict(true), { signal });
  if (btnUndo) btnUndo.addEventListener('click', () => triggerUndo(true), { signal });

  const btnCopyAlias = document.getElementById('arks-btn-copy-alias');
  if (btnCopyAlias) {
    btnCopyAlias.addEventListener('click', () => {
      if (navigator.clipboard) navigator.clipboard.writeText('alias git=arks').catch(() => {});
      const lbl = document.getElementById('arks-copy-label');
      if (lbl) {
        lbl.textContent = 'Copied ✓';
        schedule(() => { lbl.textContent = 'Copy'; }, 1600);
      }
      announce('Copied alias git=arks');
    }, { signal });
  }

  canvas.addEventListener('pointerdown', () => {
    const order = ['git', 'arks', 'kinetic'];
    selectInteractiveEngine(order[(order.indexOf(state.engine) + 1) % order.length]);
  }, { signal });

  function scrub(clientX, forceRestart) {
    const rect = elTimeline.getBoundingClientRect();
    const frac = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
    const sec = frac * DURATION;
    let targetIdx = 0;
    for (let i = CUES.length - 1; i >= 0; i--) {
      if (sec >= CUES[i].t) { targetIdx = i; break; }
    }
    if (forceRestart || targetIdx !== state.cueIdx) {
      enterCue(targetIdx, { forceVoice: true, exitSandbox: true });
    }
  }

  let dragging = false;
  elTimeline.addEventListener('pointerdown', (e) => { dragging = true; elTimeline.setPointerCapture(e.pointerId); scrub(e.clientX, true); }, { signal });
  elTimeline.addEventListener('pointermove', (e) => { if (dragging) scrub(e.clientX, false); }, { signal });
  elTimeline.addEventListener('pointerup', () => { dragging = false; }, { signal });
  elTimeline.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowRight') { e.preventDefault(); enterCue((state.cueIdx + 1) % CUES.length, { forceVoice: true, exitSandbox: true }); }
    else if (e.key === 'ArrowLeft') { e.preventDefault(); enterCue((state.cueIdx - 1 + CUES.length) % CUES.length, { forceVoice: true, exitSandbox: true }); }
  }, { signal });

  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      if (!transcriptModal.classList.contains('arks-hidden')) { closeTranscript(); return; }
      if (qsModal && !qsModal.classList.contains('arks-hidden')) { closeQsModal(); return; }
    }
    if (e.target && (e.target.tagName === 'INPUT' || e.target.tagName === 'TEXTAREA' || e.target.tagName === 'BUTTON' || e.target.tagName === 'A')) return;
    if (e.key === '1') selectInteractiveEngine('git');
    else if (e.key === '2') selectInteractiveEngine('arks');
    else if (e.key === '3') selectInteractiveEngine('kinetic');
    else if (e.key === 'x' || e.key === 'X') triggerConflict(true);
    else if (e.key === 'z' || e.key === 'Z') triggerUndo(true);
  }, { signal });

  window.addEventListener('resize', resizeCanvas, { signal });
  window.addEventListener('pagehide', () => {
    stopLoop();
    stopStudioVoice();
    if (io) { io.disconnect(); io = null; }
    if (mo) { mo.disconnect(); mo = null; }
    activeTimers.forEach((id) => clearTimeout(id));
    activeTimers.clear();
    if (audioCtx) { audioCtx.close().catch(() => {}); audioCtx = null; }
    ac.abort();
  }, { once: true });

  // Boot
  buildTranscript();
  resizeCanvas();
  updatePlayIcon();
  updateEngineButtons();
  updateAudioUI();
  enterCue(0, { forceVoice: false, exitSandbox: true });
  if (prefersReduced) setReducedMotion(true);
  else startLoop();
})();