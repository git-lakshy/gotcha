/* One field of dots, one shape per section: the reel, from the feed that loses it
   to the pile that keeps it. The page reads without this script. */
(() => {
  const canvas = document.querySelector('canvas.field');
  const ctx = canvas.getContext('2d');
  if (!ctx) return;
  const style = getComputedStyle(document.documentElement);
  const token = (name) => style.getPropertyValue(name).trim();
  const BLUE = token('--color-accent'), INK = token('--color-ink'), WHITE = token('--color-accent-ink');
  const PIN = token('--color-pin'), STEM = token('--color-stem'), MUTED = token('--color-muted');
  const SANS = token('--font-body'), DISPLAY = token('--font-display');
  const still = matchMedia('(prefers-reduced-motion: reduce)');
  const clamp = (v) => Math.min(1, Math.max(0, v));
  const ease = (t) => (t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2);

  /* ---------- the sample library, read from the page ---------- */
  const reels = [...document.querySelectorAll('.reels li')].map((li) => ({
    title: li.querySelector('.title').textContent,
    meta: li.querySelector('.meta').textContent,
    cat: li.dataset.cat, month: +li.dataset.month, place: li.dataset.place || '',
    lat: +li.dataset.lat || 0, lon: +li.dataset.lon || 0,
    words: `${li.querySelector('.title').textContent} ${li.dataset.words} ${li.dataset.cat} ${li.dataset.place || ''}`.toLowerCase(),
  })).reverse(); // oldest first, the order they were saved
  const CATS = ['food', 'travel', 'shopping', 'fitness', 'tech', 'learning', 'entertainment', 'other'];
  const MONTHS = ['July', 'August', 'September', 'October', 'November', 'December'];
  const fiveFood = reels.filter((r) => r.cat === 'food' && r.place).slice(-5).reverse();
  const GEM = { place: 'Makalidurga', lat: 13.43, lon: 77.507 };

  let seed = 7;
  const rand = () => ((seed = (seed * 16807) % 2147483647) / 2147483647);

  let W = 0, H = 0, N = 0, stage, x, y, a, hue, fx, fy, fa, s1, s2;
  let shapes = {}, labels = {}, pins = {}, frames = [], pile, feedPeriod = 1;
  let scene = 'feed', asked = null, began = 0, clock = 0, last = 0, progress = 0, covered = false;
  let paused = still.matches, running = false;
  const calm = () => still.matches && paused; // reduced motion, and Play not pressed
  const pointer = { x: -999, y: -999 };

  /* ---------- shapes: draw, then put dots where the drawing is ---------- */
  const off = document.createElement('canvas');
  const pen = off.getContext('2d', { willReadFrequently: true });

  /** Returns [x, y, alpha, isBlue] for every dot. */
  function sample(draw) {
    const { w, h } = stage;
    off.width = Math.ceil(w);
    off.height = Math.ceil(Math.max(h, draw.height || h));
    pen.clearRect(0, 0, off.width, off.height);
    pen.fillStyle = pen.strokeStyle = BLUE;
    pen.lineWidth = 3;
    draw(pen);
    const px = pen.getImageData(0, 0, off.width, off.height).data;
    const cells = [], sums = [];
    let total = 0;
    for (let j = 0; j < off.height; j += 2) for (let i = 0; i < off.width; i += 2) {
      const at = (j * off.width + i) * 4, v = px[at + 3] / 255;
      if (v > 0.04) { total += v; cells.push(i, j, v, px[at + 2] > 150 ? 1 : 0); sums.push(total); }
    }
    const out = new Float32Array(N * 4);
    for (let k = 0; k < N && sums.length; k++) {
      const want = ((k + rand()) / N) * total; // evenly through the drawing
      let lo = 0, hi = sums.length - 1;
      while (lo < hi) { const mid = (lo + hi) >> 1; if (sums[mid] < want) lo = mid + 1; else hi = mid; }
      out[k * 4] = cells[lo * 4] + rand() * 2 + stage.x;
      out[k * 4 + 1] = cells[lo * 4 + 1] + rand() * 2 + stage.y;
      out[k * 4 + 2] = 0.4 + 0.6 * cells[lo * 4 + 2];
      out[k * 4 + 3] = cells[lo * 4 + 3];
    }
    for (let k = N - 1; k > 0; k--) { // shuffle, so neighbours scatter while travelling
      const j = Math.floor(rand() * (k + 1));
      for (let c = 0; c < 4; c++) { const t = out[k * 4 + c]; out[k * 4 + c] = out[j * 4 + c]; out[j * 4 + c] = t; }
    }
    return out;
  }

  /** A reel as a phone shows it: play in the middle, actions up the side, who and what below. */
  function reel(g, px, py, w, h, strength = 1) {
    g.save();
    g.beginPath(); g.roundRect(px, py, w, h, Math.max(3, w * 0.09));
    g.globalAlpha = 0.05 * strength; g.fill();
    g.globalAlpha = strength; g.lineWidth = 7; g.stroke();
    g.globalAlpha = strength;
    g.fillStyle = g.strokeStyle = INK;
    const cx = px + w * 0.46, cy = py + h * 0.42, t = w * 0.16;
    g.beginPath(); g.moveTo(cx - t * 0.7, cy - t); g.lineTo(cx + t, cy); g.lineTo(cx - t * 0.7, cy + t); g.fill();
    const rx = px + w * 0.84, r = w * 0.065;
    if (w < 60) {
      for (let i = 0; i < 3; i++) { g.beginPath(); g.arc(rx, py + h * (0.56 + i * 0.13), r, 0, 7); g.fill(); }
    } else {
      const heart = py + h * 0.52;
      g.beginPath(); g.moveTo(rx, heart + r * 1.2);
      g.bezierCurveTo(rx - r * 2.2, heart - r * 0.4, rx - r * 0.8, heart - r * 1.7, rx, heart - r * 0.4);
      g.bezierCurveTo(rx + r * 0.8, heart - r * 1.7, rx + r * 2.2, heart - r * 0.4, rx, heart + r * 1.2); g.fill();
      g.lineWidth = Math.max(2.5, w * 0.022);
      g.beginPath(); g.arc(rx, py + h * 0.63, r, 0, 7); g.stroke();
      g.beginPath(); g.moveTo(rx - r, py + h * 0.73); g.lineTo(rx + r * 1.1, py + h * 0.715); g.lineTo(rx, py + h * 0.765); g.closePath(); g.stroke();
      g.beginPath(); g.arc(px + w * 0.15, py + h * 0.83, w * 0.07, 0, 7); g.fill();
      g.fillRect(px + w * 0.27, py + h * 0.815, w * 0.32, h * 0.022);
      g.fillRect(px + w * 0.09, py + h * 0.885, w * 0.56, h * 0.018);
      g.fillRect(px + w * 0.09, py + h * 0.925, w * 0.4, h * 0.018);
    }
    g.restore();
  }

  function mapScene(view) {
    const box = view === 'city' ? GotchaMap.CITY : GotchaMap.REGION;
    const at = GotchaMap.project(box, stage.w, stage.h);
    return { at, dots: sample((g) => {
      GotchaMap.base(g, at, view);
      if (view === 'region') {
        g.globalAlpha = 1; g.fillStyle = INK;
        for (const [, lon, lat] of GotchaMap.outings) { g.beginPath(); g.arc(at.x(lon), at.y(lat), 5, 0, 7); g.fill(); }
      }
    }) };
  }

  /** Pins and names for some places on the city map, one pin per area. */
  function spots(at, list) {
    const seen = new Map();
    for (const r of list) if (r.place && !seen.has(r.place) && GotchaMap.inside(r, GotchaMap.CITY)) seen.set(r.place, { x: at.x(r.lon), y: at.y(r.lat), name: r.place });
    const names = GotchaMap.areas.filter(([name]) => !seen.has(name)).map(([name, lon, lat]) => [name, at.x(lon), at.y(lat)]);
    return { pins: [...seen.values()], names };
  }

  // Four chat bubbles with 10px between them, under a line of label.
  const chatRow = (w, h) => Math.min((h - 56) / 4, w * 0.42);
  const chatTop = (h, row) => 26 + (h - 26 - row * 4 - 30) / 2;

  function build() {
    seed = 7;
    const { w, h } = stage;
    shapes = {}; labels = {}; pins = {};

    const fw = Math.min(w / 3.4, 190), fh = fw * 1.72, gap = 22, cols = 3;
    const each = Math.ceil(h / (fh + gap)) + 1;
    feedPeriod = each * (fh + gap);
    const feed = (g) => {
      for (let c = 0; c < cols; c++) for (let r = 0; r < each; r++)
        reel(g, c * (w - fw) / (cols - 1), (r * (fh + gap) + c * (fh * 0.37)) % (feedPeriod - fh), fw, fh);
    };
    feed.height = feedPeriod;
    shapes.feed = sample(feed);

    // The group chat on the left, one reel forwarded to us on the right.
    shapes.share = sample((g) => {
      const bh = chatRow(w, h), bw = bh * 0.82;
      const top = chatTop(h, bh);
      for (let i = 0; i < 4; i++) {
        const py = top + i * (bh + 10), strength = i === 2 ? 1 : 0.35;
        g.save(); g.globalAlpha = strength; g.lineWidth = 2.5;
        g.fillStyle = g.strokeStyle = i === 2 ? BLUE : INK;
        g.beginPath(); g.arc(9, py + bh - 14, 8, 0, 7); g.fill();
        g.beginPath(); g.roundRect(24, py, bw + 20, bh, 18); g.stroke();
        g.restore();
        reel(g, 34, py + 7, bw, bh - 14, strength);
      }
      const big = Math.min(w * 0.4, h * 0.34), bx = w - big - 2, by = (h - big * 1.72) / 2;
      reel(g, bx, by, big, big * 1.72);
      const from = 24 + bw + 30, mid = top + 2 * (bh + 10) + bh / 2;
      g.save(); g.setLineDash([3, 10]); g.lineWidth = 4;
      g.beginPath(); g.moveTo(from, mid); g.quadraticCurveTo((from + bx) / 2, mid + 30, bx - 14, h / 2); g.stroke();
      g.restore();
      g.beginPath(); g.moveTo(bx - 6, h / 2); g.lineTo(bx - 22, h / 2 - 5); g.lineTo(bx - 17, h / 2 + 13); g.fill();
    });
    labels.share = [['your group chat', 24, chatTop(h, chatRow(w, h)) - 10]];

    shapes.read = sample((g) => {
      const sw = w / 5, sh = sw * 1.4, amp = Math.min(h * 0.11, 70), under = 2 * sh + 18;
      const top = Math.max(0, (h - (under + amp + 160)) / 2);
      for (let i = 0; i < 8; i++) reel(g, (i % 4) * (w / 4) + 6, top + Math.floor(i / 4) * (sh + 14) + 4, sw, sh);
      const wave = top + under + 56 + amp / 2, caption = wave + amp / 2 + 30;
      for (let i = 0; i < 64; i++) { const t = 6 + Math.abs(Math.sin(i * 0.7) * Math.sin(i * 0.23)) * amp; g.fillRect(6 + i * (w / 66), wave - t / 2, 4, t); }
      for (let i = 0; i < 3; i++) g.fillRect(6, caption + 16 + i * 20, w * [0.82, 0.64, 0.4][i], 6);
      labels.read = [['8 frames', 6, top + under + 16], ['sound', 6, top + under + 46], ['caption and your note', 6, caption]];
    });

    labels.file = [];
    shapes.file = sample((g) => {
      const rowH = h / 8;
      const most = Math.max(...CATS.map((c) => reels.filter((v) => v.cat === c).length));
      CATS.forEach((cat, r) => {
        const n = reels.filter((v) => v.cat === cat).length;
        const base = (r + 1) * rowH - 6;
        g.fillStyle = BLUE; g.globalAlpha = 0.55; g.fillRect(0, base, w, 1.5);
        g.globalAlpha = 1;
        const size = Math.min(rowH * 0.72, (w * 0.64) / (most * 0.66));
        for (let i = 0; i < n; i++) reel(g, w * 0.36 + i * size * 0.66, base - size - 3, size * 0.55, size);
        labels.file.push([`${cat}  ${n}`, 0, base - 8]);
      });
    });

    const city = mapScene('city');
    shapes.food = city.dots;
    const food = spots(city.at, fiveFood);
    pins.food = food.pins; labels.food = food.names;

    const region = mapScene('region');
    shapes.gem = region.dots;
    pins.gem = [{ x: region.at.x(GEM.lon), y: region.at.y(GEM.lat), name: GEM.place, big: true }];
    labels.gem = [['Bengaluru', region.at.x(77.57), region.at.y(12.97)], ...GotchaMap.outings.map(([name, lon, lat]) => [name, region.at.x(lon) + 9, region.at.y(lat) + 4])];

    if (asked) answer(asked);
    buildPile();
  }

  /** What a search looks like: pins when the matches have places, else the word itself. */
  function answer(hit) {
    const { w, h } = stage;
    const city = mapScene('city');
    const found = spots(city.at, hit.reels);
    if (found.pins.length) {
      shapes.asked = city.dots; pins.asked = found.pins; labels.asked = found.names;
      return;
    }
    pins.asked = []; labels.asked = [];
    shapes.asked = sample((g) => {
      g.textAlign = 'center'; g.textBaseline = 'middle';
      let size = h * 0.3;
      g.font = `800 ${size}px ${DISPLAY}`;
      size *= Math.min(1, (w * 0.94) / g.measureText(hit.word).width);
      g.font = `800 ${size}px ${DISPLAY}`;
      g.fillText(hit.word, w / 2, h / 2);
    });
  }

  /* ---------- the pile: one small reel per save, stacked by month ---------- */
  function buildPile() {
    const narrow = W < 900;
    const left = narrow ? 14 : W * 0.34, width = W - left - (narrow ? 14 : 60);
    const base = H - 74, col = width / MONTHS.length, across = narrow ? 1 : 2;
    const nav = document.querySelector('.bar').offsetHeight, words = document.querySelector('.source');
    const room = base - nav - (narrow ? words.offsetTop + words.offsetHeight + 56 : 190);
    const rows = Math.max(1, ...MONTHS.map((_, m) => Math.ceil(reels.filter((r) => r.month === m).length / across)));
    const fw = Math.max(10, Math.min(col * (narrow ? 0.6 : 0.38), 60, (room / rows - 6) / 1.65)), fh = fw * 1.65;
    const fill = MONTHS.map(() => 0);
    frames = reels.map((r) => {
      const i = fill[r.month]++;
      return { r, x: left + r.month * col + (col - across * (fw + 6) + 6) / 2 + (i % across) * (fw + 6), y: base - (Math.floor(i / across) + 1) * (fh + 6), w: fw, h: fh };
    });
    const per = Math.floor(N / Math.max(1, frames.length));
    pile = new Float32Array(N * 4); // x, y, alpha, which frame
    for (let k = 0; k < N; k++) {
      const i = Math.floor(k / per), f = frames[i];
      if (!f) continue;
      const j = k % per;
      let px = rand() * f.w, py = rand() * f.h, strength = 0.35;
      if (j < per * 0.6) { // outline
        strength = 0.95;
        if (rand() < f.w / (f.w + f.h)) py = rand() < 0.5 ? 0 : f.h; else px = rand() < 0.5 ? 0 : f.w;
      } else if (j < per * 0.82) { // play triangle
        strength = 1;
        const u = rand(), v = rand() * (1 - u);
        px = f.w * (0.34 + 0.38 * v); py = f.h * 0.5 + f.w * 0.22 * (2 * u + v - 1);
      }
      pile.set([f.x + px, f.y + py, strength, i], k * 4);
    }
    Object.assign(pile, { base, left, col, tall: Math.max(...fill.map((n) => Math.ceil(n / across))) * (fh + 6) });
  }

  function resize() {
    W = innerWidth; H = innerHeight;
    const dpr = Math.min(devicePixelRatio || 1, 2);
    canvas.width = W * dpr; canvas.height = H * dpr;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    const narrow = W < 900;
    stage = narrow
      // above the words, which sit at the bottom of the screen
      ? { x: 24, y: 108, w: W - 48, h: Math.max(140, Math.min(H * 0.54, H - document.querySelector('.scene--hero .copy').offsetHeight - 148)) }
      : { x: W > 1440 ? W / 2 + 40 : W * 0.52, y: 110, w: Math.min(W * 0.43, 640), h: H - 190 };
    const count = W < 560 ? 3800 : narrow ? 6500 : 10000;
    if (count !== N) {
      N = count;
      [x, y, a, hue, fx, fy, fa, s1, s2] = Array.from({ length: 9 }, () => new Float32Array(N));
      for (let k = 0; k < N; k++) { x[k] = Math.random() * W; y[k] = Math.random() * H; s1[k] = Math.random(); s2[k] = Math.random(); }
    }
    build();
  }

  function change(next, again) {
    if (next === scene && !again) return;
    scene = next;
    fx.set(x); fy.set(y); fa.set(a);
    began = performance.now();
    wake();
  }

  /* ---------- where dot k wants to be right now ---------- */
  const want = [0, 0, 0, 0];
  function target(k) {
    if (scene === 'pile') {
      const order = pile[k * 4 + 3], arrived = clamp((progress * 1.08 * frames.length - order) / 1.6);
      const fall = calm() ? (arrived > 0 ? 1 : 0) : 1 - (1 - arrived) ** 3;
      want[0] = pile[k * 4] + (1 - fall) * (s1[k] - 0.5) * 120;
      want[1] = pile[k * 4 + 1] - (1 - fall) * (H * 0.45 + s2[k] * 200);
      want[2] = pile[k * 4 + 2] * arrived;
      want[3] = 0;
      return;
    }
    const set = shapes[scene] || shapes.feed;
    want[0] = set[k * 4]; want[1] = set[k * 4 + 1]; want[2] = set[k * 4 + 2]; want[3] = set[k * 4 + 3];
    if (scene === 'feed') {
      // Reels rise and come apart near the top: the ones you scroll past.
      const top = stage.y, rel = (((want[1] - top - clock * 38) % feedPeriod) + feedPeriod) % feedPeriod;
      const gone = clamp(1 - rel / (stage.h * 0.3));
      want[1] = top + rel - gone * gone * 60 * s2[k];
      want[0] += (s1[k] - 0.5) * 140 * gone * gone;
      want[2] *= (1 - gone) * clamp((stage.h - rel) / 60);
    }
  }

  function wake() { if (!running && !covered) { running = true; last = performance.now(); requestAnimationFrame(tick); } }

  const LEVELS = 8;
  const buckets = Array.from({ length: LEVELS * 2 }, () => []);

  function tick(now) {
    const dt = Math.min(50, now - last) / 1000; last = now;
    const moving = !paused;
    if (moving) clock += dt;
    const m = calm() ? 1 : clamp((now - began) / 1700);
    ctx.clearRect(0, 0, W, H);
    const piling = scene === 'pile';
    for (const b of buckets) b.length = 0;
    for (let k = 0; k < N; k++) {
      target(k);
      const t = ease(clamp(m * 1.45 - s1[k] * 0.45));
      const loose = calm() ? 0 : Math.sin(Math.PI * t);
      let px = fx[k] + (want[0] - fx[k]) * t + loose * (Math.sin(fy[k] * 0.021 + s2[k] * 6) * 26 + (s2[k] - 0.5) * 70);
      let py = fy[k] + (want[1] - fy[k]) * t + loose * (Math.cos(fx[k] * 0.019 + s1[k] * 6) * 26 + (s1[k] - 0.5) * 70);
      a[k] = fa[k] + (want[2] - fa[k]) * t;
      if (t > 0.5) hue[k] = want[3];
      if (moving) { px += Math.sin(clock * 0.9 + s1[k] * 6.28) * 0.7; py += Math.cos(clock * 0.7 + s2[k] * 6.28) * 0.7; }
      x[k] = px; y[k] = py;
      if (a[k] < 0.04) continue;
      const dx = px - pointer.x, dy = py - pointer.y, d = dx * dx + dy * dy;
      if (d < 4900 && !calm()) { const push = (1 - Math.sqrt(d) / 70) * 34 / (Math.sqrt(d) + 0.01); px += dx * push; py += dy * push; }
      buckets[(hue[k] ? LEVELS : 0) + Math.min(LEVELS - 1, Math.floor(a[k] * LEVELS))].push(px, py);
    }
    // One fill per shade: thousands of dots, sixteen draw calls.
    const dot = piling ? 2.2 : 2.4;
    buckets.forEach((b, i) => {
      if (!b.length) return;
      ctx.fillStyle = piling ? WHITE : i >= LEVELS ? BLUE : INK;
      ctx.globalAlpha = ((i % LEVELS) + 1) / LEVELS;
      ctx.beginPath();
      for (let j = 0; j < b.length; j += 2) ctx.rect(b[j], b[j + 1], dot, dot);
      ctx.fill();
    });
    if (piling) drawPile(); else drawMarks(m);
    ctx.globalAlpha = 1;
    // Sleep when nothing can change any more.
    if (!covered && (moving || m < 1 || pointer.x > -900)) requestAnimationFrame(tick); else running = false;
  }

  function halo(text, px, py) {
    ctx.lineWidth = 4; ctx.strokeStyle = WHITE; ctx.lineJoin = 'round';
    ctx.strokeText(text, px, py);
    ctx.fillText(text, px, py);
  }

  /** Names, and the red pins, which drop in once the map has formed. */
  function drawMarks(m) {
    const size = (p) => (p.big ? 1.5 : 1.05) * (W < 560 ? 0.8 : 1);
    const taken = []; // boxes already spoken for: [left, top, right, bottom]
    const free = (b) => b[0] >= 4 && b[2] <= W - 4 && !taken.some((t) => b[0] < t[2] && b[2] > t[0] && b[1] < t[3] && b[3] > t[1]);
    const marks = (pins[scene] || []).map((p) => ({ p, s: size(p), x: stage.x + p.x, y: stage.y + p.y }));
    for (const { x: px, y: py, s } of marks) taken.push([px - 9 * s, py - 32 * s, px + 9 * s, py + 2]);
    // Each pin's name goes right, left or under it, wherever there is room.
    ctx.font = `600 15px ${SANS}`;
    for (const mark of marks) {
      const { p, s, x: px, y: py } = mark, wide = ctx.measureText(p.name).width;
      const spots = [[px + 12 * s, py - 18 * s], [px - 12 * s - wide, py - 18 * s], [px - wide / 2, py + 18], [px - wide / 2, py - 34 * s - 6]];
      const box = ([lx, ly]) => [lx - 2, ly - 13, lx + wide + 2, ly + 5];
      mark.at = spots.find((spot) => free(box(spot))) || spots[0];
      taken.push(box(mark.at));
    }

    ctx.globalAlpha = clamp((m - 0.6) / 0.4);
    ctx.fillStyle = MUTED; ctx.font = `14px ${SANS}`;
    for (const [text, lx, ly] of labels[scene] || []) {
      const px = stage.x + lx, py = stage.y + ly;
      if (free([px, py - 12, px + ctx.measureText(text).width, py + 4])) halo(text, px, py);
    }
    marks.forEach(({ p, s, x: px, y: py, at }, i) => {
      const t = calm() ? 1 : clamp((m - 0.55 - i * 0.07) / 0.2);
      if (!t) return;
      const lift = (1 - t) ** 2 * 46;
      ctx.globalAlpha = t;
      if (p.big && !paused) { // a slow ring, so the one place to go stands out
        const beat = (clock % 1.8) / 1.8;
        ctx.globalAlpha = (1 - beat) * 0.6 * t; ctx.strokeStyle = PIN; ctx.lineWidth = 2;
        ctx.beginPath(); ctx.ellipse(px, py, 8 + beat * 30, (8 + beat * 30) * 0.45, 0, 0, 7); ctx.stroke();
        ctx.globalAlpha = t;
      }
      GotchaMap.pin(ctx, px, py - lift, s, PIN, STEM);
      ctx.fillStyle = INK; ctx.font = `600 15px ${SANS}`;
      halo(p.name, at[0], at[1] - lift);
    });
  }

  function drawPile() {
    ctx.globalAlpha = 1; ctx.fillStyle = WHITE; ctx.font = `14px ${SANS}`;
    MONTHS.forEach((name, i) => ctx.fillText(W < 900 ? name.slice(0, 3) : name, pile.left + i * pile.col + pile.col * 0.2, pile.base + 24));
    const shown = Math.floor(clamp(progress * 1.08) * frames.length);
    frames.forEach((f, i) => { // a red head on the reels that name a place
      if (i >= shown || !f.r.place) return;
      ctx.fillStyle = PIN; ctx.strokeStyle = WHITE; ctx.lineWidth = 1.5;
      ctx.beginPath(); ctx.arc(f.x + f.w - 2, f.y + 2, Math.max(3.5, f.w * 0.11), 0, 7); ctx.fill(); ctx.stroke();
    });
    const pinned = frames.findIndex((f) => f.r.place), latest = [frames.length - 1, 'Latest'];
    const marks = pinned === 0 ? [[0, 'First save and first pin'], latest] : [[0, 'First save'], [pinned, 'First pin'], latest];
    ctx.fillStyle = WHITE; ctx.strokeStyle = WHITE; ctx.lineWidth = 1;
    marks.forEach(([i, text], n) => {
      const f = frames[i];
      if (!f || shown <= i) return;
      const top = pile.base - pile.tall - 22 - (marks.length - 1 - n) * 20;
      const roof = Math.min(...frames.slice(0, shown).filter((o) => o.r.month === f.r.month && Math.abs(o.x - f.x) < 1).map((o) => o.y));
      ctx.beginPath(); ctx.moveTo(f.x + f.w / 2, roof - 8); ctx.lineTo(f.x + f.w / 2, top + 6); ctx.stroke();
      ctx.fillText(text, Math.min(f.x + f.w / 2 - 4, W - ctx.measureText(text).width - 8), top);
    });
  }

  /* ---------- the page drives the dots ---------- */
  const sections = [...document.querySelectorAll('[data-scene]')];
  const links = [...document.querySelectorAll('.bar nav a')];
  const library = document.querySelector('.library'), track = document.querySelector('.pile-track');
  const count = document.querySelector('.count'), when = document.querySelector('.when');
  const tip = document.querySelector('.tip'), hold = document.querySelector('.hold');

  function onScroll() {
    let current = sections[0];
    for (const s of sections) if (s.getBoundingClientRect().top <= innerHeight * 0.55) current = s;
    const lib = library.getBoundingClientRect(), t = track.getBoundingClientRect();
    covered = lib.top <= 0 && lib.bottom >= innerHeight;
    progress = clamp(-t.top / Math.max(1, t.height - innerHeight));
    const shown = Math.min(frames.length, Math.floor(progress * 1.08 * frames.length));
    count.textContent = `${shown} ${shown === 1 ? 'reel' : 'reels'} kept`;
    const latest = frames[Math.max(0, shown - 1)];
    if (latest) when.textContent = `By ${MONTHS[latest.r.month]} 2026`;
    for (const l of links) l.setAttribute('aria-current', String(l.hash === `#${current.dataset.nav || ''}`));
    hold.hidden = current === library || current.dataset.scene === 'pile';
    tip.hidden = true;
    change(current.dataset.scene === 'feed' && asked ? 'asked' : current.dataset.scene);
    wake();
  }

  /* ---------- asking the sample library, the way the bot answers ---------- */
  const form = document.querySelector('.ask'), field = form.querySelector('input');
  const found = document.querySelector('.found'), note = document.querySelector('.note');
  const FILLER = new Set(['a', 'an', 'the', 'me', 'my', 'show', 'find', 'get', 'in', 'near', 'for', 'of', 'to', 'best', 'top', 'good', 'spot', 'spots', 'place', 'places', 'reel', 'reels', '5']);
  const CATEGORIES = new Set(CATS);

  function ask(text) {
    const words = text.toLowerCase().split(/[^\p{L}\p{N}]+/u).filter((w) => w && !FILLER.has(w)).map((w) => (w === 'bangalore' || w === 'blr' ? 'bengaluru' : w));
    if (!words.length) return { words, hits: [] };
    const hits = reels.filter((r) => words.every((w) => (CATEGORIES.has(w) ? r.cat === w : r.words.includes(w)))).reverse();
    return { words, hits };
  }

  form.addEventListener('submit', (e) => {
    e.preventDefault();
    const text = field.value.trim() || field.placeholder;
    field.value = text;
    const { words, hits } = ask(text);
    const shown = hits.slice(0, 5); // one reply holds five
    found.replaceChildren(...shown.map((r) => {
      const li = document.createElement('li');
      for (const [cls, value] of [['title', r.title], ['meta', r.place || r.cat]]) { const s = document.createElement('span'); s.className = cls; s.textContent = value; li.append(s); }
      return li;
    }));
    note.textContent = !hits.length ? 'Nothing kept under that. Try food, weekend or coffee.' : hits.length > 5 ? `${hits.length} kept. Here are the newest five.` : `${hits.length} kept.`;
    const word = words.find((w) => !CATEGORIES.has(w) && w !== 'bengaluru') || words[0] || '';
    asked = shown.length ? { reels: shown, word: word.slice(0, 14) } : null;
    if (W < 900) resize(); // the answers moved the words, so the picture moves too
    else if (asked) answer(asked);
    change(asked ? 'asked' : 'feed', true);
  });

  hold.textContent = paused ? 'Play' : 'Pause';
  hold.addEventListener('click', () => { paused = !paused; hold.textContent = paused ? 'Play' : 'Pause'; wake(); });
  document.querySelector('.show-all').addEventListener('click', (e) => { document.querySelector('.reels').classList.add('all'); e.target.parentElement.hidden = true; onScroll(); });

  function tell(e) {
    const f = scene === 'pile' && frames.find((f, i) => i < progress * 1.08 * frames.length && e.clientX >= f.x - 2 && e.clientX <= f.x + f.w + 2 && e.clientY >= f.y - 2 && e.clientY <= f.y + f.h + 2);
    tip.hidden = !f;
    if (f) { tip.textContent = `${f.r.title}. ${f.r.meta}`; tip.style.transform = `translate(${Math.max(8, Math.min(e.clientX + 14, W - 296))}px, ${e.clientY - 64}px)`; }
  }
  addEventListener('pointermove', (e) => {
    if (e.pointerType === 'touch') return;
    pointer.x = e.clientX; pointer.y = e.clientY;
    tell(e);
    wake();
  }, { passive: true });
  addEventListener('click', (e) => { if (!e.target.closest('a, button, input')) tell(e); });
  document.addEventListener('pointerleave', () => { pointer.x = pointer.y = -999; });
  for (const link of document.querySelectorAll('a[data-ask]')) link.addEventListener('click', () => setTimeout(() => field.focus({ preventScroll: true })));

  let queued = false;
  addEventListener('scroll', () => {
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => { queued = false; onScroll(); });
  }, { passive: true });
  let timer;
  addEventListener('resize', () => {
    clearTimeout(timer);
    // Only the dots' home moves: no flight for a browser bar sliding away.
    timer = setTimeout(() => { resize(); began = -1e9; onScroll(); }, 150);
  });
  still.addEventListener('change', () => { paused = still.matches; hold.textContent = paused ? 'Play' : 'Pause'; change(scene, true); });

  Promise.all([document.fonts.load(`800 48px ${DISPLAY}`), document.fonts.ready]).catch(() => {}).then(() => {
    resize();
    change(scene, true);
    onScroll();
  });
})();
