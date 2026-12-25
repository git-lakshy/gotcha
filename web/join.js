/* The waitlist: a reel gets buried, and an elephant fetches it back, round and round.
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
  // Two pictures: the saved reel, then the fetch. Seconds each stays after forming.
  const HOLD = [2.6, 8.0], MORPH = 1.5;
  // Seconds into the fetch: the shuffle ends, the trunk arrives, the reel is back.
  const FOUND = 4.1, REACHED = 5.6, BACK = 7.2, END = MORPH + HOLD[1];

  let field = null, stage, W = 0, H = 0, N = 0, dpr = 1;
  let step = 0, before = 0, since = 0, time = 2, last = 0, running = false, plan;
  let paused = still.matches;

  const around = () => ({ x: stage.x - 24, y: stage.y - 24, w: stage.w + 48, h: stage.h + 48 });

  const inside = (f) => ({ x: f.x - 24, y: f.y - 24, w: f.w + 48, h: f.h + 48 });

  /** A reel of momos filling the box, in `count` dots. */
  function reel(f, count) {
    const framed = Math.round(count * 0.24);
    const food = S.place(S.PLACES.momo(), f.x + f.w * 0.045, f.y + f.h * 0.13, (f.w * 0.79) / 100);
    return S.stipple(food, count - framed, inside(f)).concat(S.stipple(S.frame(f), framed, inside(f)));
  }

  function whole() {
    let h = stage.h * 0.94, w = h * 0.56;
    if (w > stage.w * 0.86) { w = stage.w * 0.86; h = w / 0.56; }
    return reel({ x: stage.x + (stage.w - w) / 2, y: stage.y + (stage.h - h) / 2, w, h }, N);
  }

  /** The elephant below, the wall of reels above, one of them the lost one. */
  function fetching() {
    const r = Math.min(stage.w * 0.15, stage.h * 0.13);
    const head = { x: stage.x + stage.w * 0.3, y: stage.y + stage.h * 0.68 };
    const cols = 9, rows = 4, lost = { col: 6, row: 1 };
    const box = { x: stage.x, y: stage.y, w: stage.w, h: head.y - r * 1.4 - stage.y };
    const cell = { x: box.x + (lost.col + 0.5) * box.w / cols, y: box.y + (lost.row + 0.5) * box.h / rows };
    const w = Math.min(stage.w * 0.34, stage.h * 0.52 * 0.56), h = w / 0.56;
    const home = { x: stage.x + stage.w * 0.76, y: stage.y + stage.h * 0.84 - h / 2 };
    const small = Math.min(box.h / rows * 0.84, box.w / cols * 0.66 / 0.56) / h;
    plan = {
      r, w, h, cell, home, small,
      base: { x: head.x, y: head.y + r * 0.5 },
      rest: { x: head.x + r * 1.15, y: head.y + r * 1.5 },
      wall: [box.x, box.w, cols, lost.row * cols + lost.col],
    };
    const share = (part) => Math.round(N * part);
    const card = S.held(reel({ x: home.x - w / 2, y: home.y - h / 2, w, h }, share(0.36)), home.x, home.y);
    const parts = card.concat(S.elephant(head.x, head.y, r, share(0.27), around()), S.trunk(share(0.11), r * 0.27, r * 0.24), S.wall(share(0.24), box, cols, rows));
    return parts.concat(S.dust(N - parts.length, around()));
  }

  function build() {
    [whole(), fetching()].forEach((dots, i) => field.set(i, S.pack(dots)));
  }

  const ease = (from, to) => (t) => { const k = Math.min(1, Math.max(0, (t - from) / (to - from))); return k * k * (3 - 2 * k); };
  const lerp = (a, b, k) => ({ x: a.x + (b.x - a.x) * k, y: a.y + (b.y - a.y) * k });

  /** Where everything in the fetch is, `t` seconds in. */
  function fetchAt(t) {
    const { r, h, cell, home, small, base, rest, wall } = plan;
    const settle = 1 - Math.min(1, Math.max(0, (t - 0.4) / (FOUND - 0.7)));
    const found = ease(FOUND - 0.3, FOUND + 0.1)(t), reach = ease(FOUND + 0.3, REACHED)(t), bring = ease(REACHED + 0.1, BACK)(t);
    const size = small + (1 - small) * bring;
    const card = lerp(cell, home, bring);
    card.y -= Math.sin(bring * Math.PI) * r * 0.6;
    // The tip holds the reel from underneath.
    const grip = { x: card.x - plan.w * size * 0.12, y: card.y + h * size * 0.5 };
    const tip = lerp(rest, grip, reach);
    tip.x += Math.sin(time * 1.4) * 2.5; tip.y += Math.cos(time * 1.1) * 2;
    return {
      trunk: [base.x, base.y, tip.x, tip.y],
      curl: r * (1.5 - 0.7 * bring), // it tightens under the weight
      held: [card.x, card.y + (tip.y - grip.y) * reach, size],
      wall,
      // Whole cells at rest, so the shuffle lands square.
      show: [14 * settle * settle, t < FOUND - 0.3 ? 0.16 : 0, found, bring],
    };
  }

  const fetched = () => (step === 1 ? since : END);
  const said = () => (step === 0 ? 0 : since < FOUND ? 1 : 2);

  function mark() {
    steps.forEach((li, i) => (i === said() ? li.setAttribute('aria-current', 'step') : li.removeAttribute('aria-current')));
  }

  function draw() {
    const mix = Math.min(1, since / MORPH);
    field.draw({ from: before, to: step, mix, time, pile: 0, stage, pointer: { x: -999, y: -999, strength: 0 }, fetch: fetchAt(fetched()) });
  }

  function tick(now) {
    if (!field || paused) { running = false; return; }
    const dt = Math.min(0.05, (now - last) / 1000);
    last = now;
    since += dt;
    time = (time + dt) % 3600;
    if (since > MORPH + HOLD[step]) { before = step; step = (step + 1) % HOLD.length; since = 0; }
    mark();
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
    field.colors(['--color-accent', '--color-ink', '--color-pin', '--color-stem', '--color-accent-ink', '--color-muted'].map(rgb));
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

  if (paused) { step = before = 1; since = END; } // held still, the reel is already back
  mark();
  layout();
})();
