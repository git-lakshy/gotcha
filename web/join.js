/* Joining: a name goes in, and what to do next comes up. Beside it a reel gets buried and
   a boomerang brings it back, round and round. The form works without the picture. */
(() => {
  const form = document.querySelector('.signup'), input = form.querySelector('input');
  const status = document.querySelector('[role="status"]'), next = document.querySelector('.next');
  const SAID = {
    400: 'That is not an Instagram username. It looks like @name.',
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
    status.textContent = ok ? 'You joined. Now send us a reel.' : SAID[code] || 'That did not go through. Try again in a minute.';
    if (!ok) return;
    form.reset();
    input.blur(); // puts the keyboard away
    next.showModal();
  });
  next.querySelector('button').addEventListener('click', () => next.close());
  next.addEventListener('click', (e) => { if (e.target === next) next.close(); });

  const S = GotchaScenes;
  const canvas = document.querySelector('canvas.field'), hold = document.querySelector('.hold');
  const caption = document.querySelector('.steps'), steps = [...caption.children];
  const still = matchMedia('(prefers-reduced-motion: reduce)');
  const style = getComputedStyle(document.documentElement);
  // Two pictures: the saved reel, then the fetch. Seconds each stays after forming.
  const HOLD = [2.6, 8.0, 2.6, 8.0], MORPH = 1.5;
  // Seconds into the fetch: the shuffle ends, the throw arrives, the reel is back.
  const FOUND = 4.1, REACHED = 5.4, BACK = 7.3, END = MORPH + HOLD[1];

  let field = null, stage, W = 0, H = 0, N = 0, dpr = 1;
  let step = 0, before = 0, since = 0, time = 2, last = 0, running = false, plan;
  const { soft, small } = GotchaField.device();
  let paused = still.matches || soft;

  const around = () => ({ x: stage.x - 24, y: stage.y - 24, w: stage.w + 48, h: stage.h + 48 });

  const inside = (f) => ({ x: f.x - 24, y: f.y - 24, w: f.w + 48, h: f.h + 48 });

  // The places the story page leaves out, one per round.
  const LOST = ['waterfall', 'cocoa'];

  /** A reel of a place filling the box, in `count` dots. */
  function reel(f, count, name) {
    const framed = Math.round(count * 0.24);
    const food = S.place(S.PLACES[name](), f.x + f.w * 0.045, f.y + f.h * 0.13, (f.w * 0.79) / 100);
    return S.stipple(food, count - framed, inside(f)).concat(S.stipple(S.frame(f), framed, inside(f)));
  }

  function whole(name) {
    let h = stage.h * 0.94, w = h * 0.56;
    if (w > stage.w * 0.86) { w = stage.w * 0.86; h = w / 0.56; }
    return reel({ x: stage.x + (stage.w - w) / 2, y: stage.y + (stage.h - h) / 2, w, h }, N, name);
  }

  /** The boomerang below, the wall of reels above, one of them the lost one. */
  function fetching(name) {
    const r = Math.min(stage.w * 0.21, stage.h * 0.19);
    const hand = { x: stage.x + stage.w * 0.26, y: stage.y + stage.h * 0.74 };
    const cols = 9, rows = 4, lost = { col: 6, row: 1 };
    const box = { x: stage.x, y: stage.y, w: stage.w, h: stage.h * 0.5 };
    const cell = { x: box.x + (lost.col + 0.5) * box.w / cols, y: box.y + (lost.row + 0.5) * box.h / rows };
    const w = Math.min(stage.w * 0.34, stage.h * 0.56 * 0.56), h = w / 0.56;
    const home = { x: stage.x + stage.w * 0.73, y: stage.y + stage.h - h / 2 - 4 };
    const small = Math.min(box.h / rows * 0.84, box.w / cols * 0.66 / 0.56) / h;
    plan = { cell, hand, home, small, wall: [box.x, box.w, cols, lost.row * cols + lost.col] };
    const share = (part) => Math.round(N * part);
    const card = S.held(reel({ x: home.x - w / 2, y: home.y - h / 2, w, h }, share(0.36), name), home.x, home.y);
    const parts = card.concat(S.stipple(S.boomerang(hand.x, hand.y, r), share(0.2), around()), S.wall(share(0.26), box, cols, rows));
    return parts.concat(S.dust(N - parts.length, around()));
  }

  function build() {
    LOST.flatMap((name) => [whole(name), fetching(name)]).forEach((dots, i) => field.set(i, S.pack(dots)));
  }

  const ease = (from, to) => (t) => { const k = Math.min(1, Math.max(0, (t - from) / (to - from))); return k * k * (3 - 2 * k); };
  const lerp = (a, b, k) => ({ x: a.x + (b.x - a.x) * k, y: a.y + (b.y - a.y) * k });

  /** A bend from a to b, pulled towards `via`. */
  const bend = (a, via, b, k) => lerp(lerp(a, via, k), lerp(via, b, k), k);

  /** Where everything in the fetch is, `t` seconds in. */
  function fetchAt(t) {
    const { cell, hand, home, small, wall } = plan;
    const settle = 1 - Math.min(1, Math.max(0, (t - 0.4) / (FOUND - 0.7)));
    const found = ease(FOUND - 0.3, FOUND + 0.1)(t), out = ease(FOUND + 0.1, REACHED)(t), back = ease(REACHED, BACK)(t);
    // Out round one side and home round the other, so the throw makes a loop.
    const boom = back > 0
      ? bend(cell, { x: stage.x + stage.w * 0.6, y: stage.y + stage.h * 0.82 }, hand, back)
      : bend(hand, { x: stage.x, y: stage.y + stage.h * 0.18 }, cell, out);
    // On the way home it carries the reel, which ends up beside it.
    const card = back > 0 ? { x: boom.x + (home.x - hand.x) * back, y: boom.y + (home.y - hand.y) * back } : cell;
    const far = back > 0 ? 1 - back : out;
    return {
      boom: [boom.x, boom.y + Math.sin(time * 1.4) * 2, 1 - 0.45 * far, (out + back) * 4 * Math.PI + Math.sin(time * 1.1) * 0.06],
      held: [card.x, card.y, small + (1 - small) * back],
      wall,
      // Whole cells at rest, so the shuffle lands square.
      show: [14 * settle * settle, t < FOUND - 0.3 ? 0.16 : 0, found, back],
    };
  }

  const fetched = () => (step % 2 ? since : END);
  const said = () => (step % 2 === 0 ? 0 : since < FOUND ? 1 : 2);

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
    dpr = soft ? 1 : Math.min(devicePixelRatio || 1, innerWidth < 900 ? 1.5 : 1.75);
    const nav = document.querySelector('.bar').offsetHeight;
    const under = document.querySelector('.copy').getBoundingClientRect().bottom + scrollY;
    stage = W < 900
      // On a phone the picture comes after the form, which the keyboard then leaves in view.
      ? { x: 18, y: under + 20, w: W - 36, h: Math.max(200, H - under - 76) }
      : { x: W > 1440 ? W / 2 + 30 : W * 0.5, y: nav + 26, w: Math.min(W * 0.455, 660), h: H - nav - 112 };
    // The line under the picture says what the picture is doing.
    caption.classList.add('under');
    caption.style.transform = `translate(${stage.x}px, ${stage.y + stage.h + 14}px)`;
    caption.style.width = `${stage.w}px`;
    const count = 2048 * (small ? 4 : W < 600 ? 6 : 10);
    if (!field || count !== N) { field?.free(); N = count; field = GotchaField.create(canvas, N, HOLD.length); }
    if (!field) { hold.hidden = true; return; }
    // Its own height, not the window's, which the keyboard changes.
    const tall = Math.max(H, stage.y + stage.h + 56);
    canvas.style.height = `${tall}px`;
    field.colors(['--color-accent', '--color-ink', '--color-pin', '--color-stem', '--color-accent-ink', '--color-muted'].map(rgb));
    field.resize(W, tall, dpr);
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
