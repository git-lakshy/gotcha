/* The waitlist: a reel gets buried and comes back as a boomerang, round and round.
   The form works whether or not the picture does. */
(() => {
  const form = document.querySelector('.signup'), input = form.querySelector('input');
  const status = document.querySelector('[role="status"]');
  const SAID = {
    400: 'That is not an email or an Instagram handle.',
    429: 'Too many people at once. Try again in a minute.',
  };

  form.addEventListener('submit', async (e) => {
    e.preventDefault();
    const button = form.querySelector('button');
    button.disabled = true;
    let ok = false, code = 0;
    try {
      const answer = await fetch('waitlist', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ contact: input.value }) });
      ok = answer.ok; code = answer.status;
    } catch { /* offline: the message below says to try again */ }
    button.disabled = false;
    status.textContent = ok ? 'You are on the list.' : SAID[code] || 'That did not go through. Try again in a minute.';
    if (ok) form.reset();
  });

  const S = GotchaScenes;
  const canvas = document.querySelector('canvas.field'), hold = document.querySelector('.hold');
  const caption = document.querySelector('.steps'), steps = [...caption.children];
  const still = matchMedia('(prefers-reduced-motion: reduce)');
  const style = getComputedStyle(document.documentElement);
  // How long each picture stays, in seconds. The last one is the flight.
  const HOLD = [2.6, 2.4, 3.6], MORPH = 1.5;

  let field = null, stage, W = 0, H = 0, N = 0, dpr = 1;
  let step = 0, before = 0, since = 0, time = 2, last = 0, running = false;
  let paused = still.matches;

  const around = () => ({ x: stage.x - 24, y: stage.y - 24, w: stage.w + 48, h: stage.h + 48 });

  function reel() {
    let h = stage.h * 0.94, w = h * 0.56;
    if (w > stage.w * 0.86) { w = stage.w * 0.86; h = w / 0.56; }
    const f = { x: stage.x + (stage.w - w) / 2, y: stage.y + (stage.h - h) / 2, w, h };
    const framed = Math.round(N * 0.24);
    const inside = S.place(S.PLACES.momo(), f.x + f.w * 0.045, f.y + f.h * 0.13, (f.w * 0.79) / 100);
    return S.stipple(inside, N - framed, around()).concat(S.stipple(S.frame(f), framed, around()));
  }

  /** Rows of small reels: the one you wanted is somewhere in here. */
  function buried() {
    const cols = 9, rows = 7, w = stage.w / cols, h = stage.h / rows;
    const cell = (g, c, r) => { g.beginPath(); g.roundRect(stage.x + c * w + w * 0.18, stage.y + r * h + h * 0.08, w * 0.64, h * 0.84, 4); };
    const others = (g) => {
      g.lineWidth = 1.6;
      for (let c = 0; c < cols; c++) for (let r = 0; r < rows; r++) if (c !== 5 || r !== 3) { cell(g, c, r); g.stroke(); }
    };
    return S.stipple([
      { color: S.INK, alpha: 0.6, size: 1.4, draw: others },
      { color: S.BLUE, size: 1.8, count: Math.round(N * 0.04), draw: (g) => { cell(g, 5, 3); g.fill(); } },
    ], N, around());
  }

  const home = () => ({ x: stage.x + stage.w / 2, y: stage.y + stage.h * 0.68, r: Math.min(stage.w * 0.3, stage.h * 0.3) });

  function build() {
    const at = home();
    // Fewer dots than the rest, so the grain shows instead of a solid shape.
    const solid = Math.round(N * 0.4);
    const thrown = S.stipple(S.boomerang(at.x, at.y, at.r), solid, around()).concat(S.dust(N - solid, around()));
    [reel(), buried(), thrown].forEach((dots, i) => field.set(i, S.pack(dots)));
  }

  function mark() {
    steps.forEach((li, i) => (i === step ? li.setAttribute('aria-current', 'step') : li.removeAttribute('aria-current')));
  }

  function draw() {
    const mix = Math.min(1, since / MORPH);
    // The throw starts once the shape has formed and lands as the hold ends.
    const flight = step === 2 ? Math.min(1, Math.max(0, (since - MORPH) / (HOLD[2] - 0.4))) : 0;
    const eased = flight * flight * (3 - 2 * flight);
    field.draw({ from: before, to: step, mix, time, pile: eased, stage, pointer: { x: -999, y: -999, strength: 0 } });
  }

  function tick(now) {
    if (!field || paused) { running = false; return; }
    const dt = Math.min(0.05, (now - last) / 1000);
    last = now;
    since += dt;
    time = (time + dt) % 3600;
    if (since > MORPH + HOLD[step]) { before = step; step = (step + 1) % HOLD.length; since = 0; mark(); }
    draw();
    requestAnimationFrame(tick);
  }

  function wake() {
    if (running || !field) return;
    if (paused) { draw(); return; }
    running = true;
    last = performance.now();
    requestAnimationFrame(tick);
  }

  function rgb(name) {
    const g = document.createElement('canvas').getContext('2d');
    g.fillStyle = style.getPropertyValue(name).trim();
    g.fillRect(0, 0, 1, 1);
    return [...g.getImageData(0, 0, 1, 1).data].slice(0, 3).map((v) => v / 255);
  }

  function layout() {
    W = innerWidth; H = innerHeight;
    dpr = Math.min(devicePixelRatio || 1, 1.75);
    const nav = document.querySelector('.bar').offsetHeight;
    stage = W < 900
      // On a phone the picture takes whatever the words leave above them.
      ? { x: 18, y: nav + 54, w: W - 36, h: Math.max(120, document.querySelector('.copy').getBoundingClientRect().top + scrollY - nav - 104) }
      : { x: W > 1440 ? W / 2 + 30 : W * 0.5, y: nav + 26, w: Math.min(W * 0.455, 660), h: H - nav - 112 };
    // The line under the picture says what the picture is doing.
    caption.classList.add('under');
    caption.style.transform = `translate(${stage.x}px, ${stage.y + stage.h + 14}px)`;
    caption.style.width = `${stage.w}px`;
    const count = 2048 * (W < 600 ? 6 : 10);
    if (!field || count !== N) { field?.free(); N = count; field = GotchaField.create(canvas, N, HOLD.length); }
    if (!field) { hold.hidden = true; return; }
    field.colors(['--color-accent', '--color-ink', '--color-pin', '--color-stem', '--color-accent-ink'].map(rgb));
    field.resize(W, H, dpr);
    build();
    wake();
  }

  hold.textContent = paused ? 'Play' : 'Pause';
  hold.addEventListener('click', () => { paused = !paused; hold.textContent = paused ? 'Play' : 'Pause'; wake(); });
  still.addEventListener('change', () => { paused = still.matches; hold.textContent = paused ? 'Play' : 'Pause'; wake(); });
  canvas.addEventListener('webglcontextlost', (e) => { e.preventDefault(); field = null; });
  canvas.addEventListener('webglcontextrestored', () => { layout(); });
  let resizing;
  addEventListener('resize', () => {
    clearTimeout(resizing);
    // A phone's address bar or keyboard is not a new screen.
    resizing = setTimeout(() => { if (innerWidth !== W) layout(); }, 160);
  });

  if (paused) { step = before = 2; since = MORPH; } // held still, it shows the boomerang
  mark();
  layout();
})();
