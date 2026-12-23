/* The story: which shape the dots should be, and when. Shapes come from
   scenes.js and the maps, the drawing from field.js. The page reads without any
   of it. */
(() => {
  const S = GotchaScenes;
  const canvas = document.querySelector('canvas.field');
  const tags = document.querySelector('.tags');
  const still = matchMedia('(prefers-reduced-motion: reduce)');
  const style = getComputedStyle(document.documentElement);
  const token = (name) => style.getPropertyValue(name).trim();
  const DISPLAY = token('--font-display'), BODY = token('--font-body');
  const clamp = (v) => Math.min(1, Math.max(0, v));

  /* ---------- the kept reels, read from the page ---------- */
  const reels = [...document.querySelectorAll('.kept li')].map((li) => ({
    title: li.querySelector('.title').textContent,
    meta: li.querySelector('.meta').textContent,
    cat: li.dataset.cat, month: +li.dataset.month, place: li.dataset.place || '',
    lat: +li.dataset.lat || 0, lon: +li.dataset.lon || 0,
    words: `${li.querySelector('.title').textContent} ${li.dataset.words} ${li.dataset.cat} ${li.dataset.place || ''}`.toLowerCase(),
  })).reverse(); // oldest first, the order they were saved
  const CATS = ['food', 'travel', 'shopping', 'fitness', 'tech', 'learning', 'entertainment', 'other'];
  const MONTHS = ['July', 'August', 'September', 'October', 'November', 'December'];
  const newestFood = reels.filter((r) => r.cat === 'food' && r.place).slice(-5).reverse();
  const GEM = { place: 'Makalidurga', lat: 13.43, lon: 77.507 };
  const CAPTIONS = { waterfall: 'go when it rains', momo: 'these momos, trust me', sunrise: '4 am start, worth it' };

  const NAMES = ['feed', 'falls-reel', 'falls', 'momo-reel', 'momo', 'sun-reel', 'sunrise', 'food', 'gem', 'pile', 'ask-a', 'ask-b'];
  const SLOT = Object.fromEntries(NAMES.map((n, i) => [n, i]));

  /* ---------- state ---------- */
  let W = 0, H = 0, N = 0, dpr = 1, narrow = false, stage, field = null;
  let built = [], marks = [], places = {}, pile = [];
  let from = 0, to = 0, mix = 1, time = 2, progress = 0, poured = 0;
  let asked = null, askSlot = SLOT['ask-a'], covered = false;
  let paused = still.matches, running = false, last = 0, slow = 0;
  const pointer = { x: -999, y: -999, strength: 0, tx: -999, ty: -999, on: 0 };

  /* ---------- the room the pictures have ---------- */
  const fit = () => {
    const k = Math.min(stage.w / 104, stage.h / 128);
    return { k, x: stage.x + (stage.w - 100 * k) / 2, y: stage.y + (stage.h - 126 * k) / 2 };
  };
  const reelBox = () => {
    let h = stage.h * 0.94, w = h * 0.56;
    if (w > stage.w * 0.86) { w = stage.w * 0.86; h = w / 0.56; }
    return { x: stage.x + (stage.w - w) / 2, y: stage.y + (stage.h - h) / 2, w, h };
  };
  const inside = (f) => ({ k: (f.w * 0.79) / 100, x: f.x + f.w * 0.045, y: f.y + f.h * 0.13 });
  const around = () => ({ x: stage.x - 24, y: stage.y - 24, w: stage.w + 48, h: stage.h + 48 });

  /* ---------- shapes ---------- */
  const framed = () => Math.round(N * 0.22);

  function placeDots(name) {
    if (!places[name]) {
      S.reseed(31 + name.length);
      const at = fit();
      places[name] = { at, dots: S.stipple(S.place(S.PLACES[name](), at.x, at.y, at.k), N - framed(), around()) };
    }
    return places[name];
  }

  const open = (name) => ({ dots: placeDots(name).dots.concat(S.dust(framed(), around())) });

  /** The same dots as the open place, gathered inside a reel. */
  function inReel(name) {
    const { at, dots } = placeDots(name);
    const f = reelBox();
    const captions = [
      { cls: 'caption', text: 'from the group chat', x: f.x + f.w * 0.19, y: f.y + f.h * 0.875 - 10 },
      { cls: 'caption quiet', text: CAPTIONS[name], x: f.x + f.w * 0.07, y: f.y + f.h * 0.955 - 23 },
    ];
    return { dots: S.shrink(dots, at, inside(f)).concat(S.stipple(S.frame(f), framed(), around())), tags: captions };
  }

  /** Columns of small reels, each with a place in it, forever rising. */
  function feed() {
    const cols = stage.w < 520 ? 2 : 3, gap = 22;
    const fw = Math.min(stage.w / (cols + 0.45), 196), fh = fw * 1.62;
    const apart = Math.min((stage.w - cols * fw) / (cols - 1), 44);
    const left = stage.x + (stage.w - cols * fw - (cols - 1) * apart) / 2;
    const each = Math.ceil(stage.h / (fh + gap)) + 1, period = each * (fh + gap);
    const names = Object.keys(S.PLACES);
    const mini = [];
    for (let c = 0; c < cols; c++) for (let r = 0; r < each; r++) {
      const x = left + c * (fw + apart);
      const at = (r * (fh + gap) + c * fh * 0.37) % period;
      // A reel that runs off the end of the loop is drawn again at its start.
      for (const y of at + fh > period ? [stage.y + at, stage.y + at - period] : [stage.y + at]) {
        mini.push({ x, y, layers: S.place(S.PLACES[names[(c + r * 2) % names.length]](), x + fw * 0.06, y + fh * 0.08, (fw * 0.88) / 100) });
      }
    }
    const paint = (dark) => (g) => {
      for (const m of mini) {
        g.save();
        if (!dark) { g.lineWidth = 2.6; g.beginPath(); g.roundRect(m.x, m.y, fw, fh, fw * 0.09); g.stroke(); }
        for (const l of m.layers) if ((l.color === S.INK || l.color === S.BLACK) === dark) { g.save(); l.draw(g); g.restore(); }
        if (dark) {
          g.beginPath(); g.arc(m.x + fw * 0.13, m.y + fh * 0.9, fw * 0.05, 0, 7); g.fill();
          g.fillRect(m.x + fw * 0.23, m.y + fh * 0.885, fw * 0.4, 3);
          g.fillRect(m.x + fw * 0.08, m.y + fh * 0.945, fw * 0.55, 3);
        }
        g.restore();
      }
    };
    S.reseed(3);
    const bounds = { x: stage.x - 8, y: stage.y, w: stage.w + 16, h: period };
    const motion = { kind: S.FEED, p: stage.y, q: period, size: 1.6 };
    return { dots: S.stipple([{ ...motion, color: S.BLUE, draw: paint(false) }, { ...motion, color: S.INK, weight: 1.15, draw: paint(true) }], N, bounds) };
  }

  /* ---------- maps ---------- */
  const measure = document.createElement('canvas').getContext('2d');

  /** Names beside pins, each where there is room, then area names in what is left. */
  function name(pins, others) {
    const taken = [], out = [];
    const free = (b) => b[0] >= 4 && b[2] <= W - 4 && !taken.some((t) => b[0] < t[2] && b[2] > t[0] && b[1] < t[3] && b[3] > t[1]);
    for (const p of pins) taken.push([p.x - 10 * p.size, p.y - 35 * p.size, p.x + 10 * p.size, p.y + 2]);
    measure.font = `600 15px ${BODY}`;
    for (const p of pins) {
      const wide = measure.measureText(p.name).width + 4, s = p.size;
      const spots = [[p.x + 13 * s, p.y - 34 * s], [p.x - 13 * s - wide, p.y - 34 * s], [p.x - wide / 2, p.y + 6], [p.x - wide / 2, p.y - 36 * s - 20]];
      const box = ([x, y]) => [x, y, x + wide, y + 20];
      const at = spots.find((spot) => free(box(spot))) || spots[0];
      taken.push(box(at));
      out.push({ cls: 'spot', text: p.name, x: at[0], y: at[1] });
    }
    measure.font = `14px ${BODY}`;
    for (const [text, x, y] of others) {
      const box = [x, y - 9, x + measure.measureText(text).width, y + 9];
      if (free(box)) { taken.push(box); out.push({ cls: 'area', text, x, y: y - 9 }); }
    }
    return out;
  }

  /** A faint grain that fades out from a centre: the ground the roads lie on. */
  const ground = (x, y, r, count) => ({ count, alpha: 0.42, size: 1.3, draw: (g) => {
    const fade = g.createRadialGradient(x, y, 0, x, y, r);
    fade.addColorStop(0, S.mask(0.8)); fade.addColorStop(0.6, S.mask(0.5)); fade.addColorStop(1, S.mask(0));
    g.fillStyle = fade; g.beginPath(); g.arc(x, y, r, 0, 7); g.fill();
  } });

  function cityMap(list) {
    const at = GotchaMap.project(GotchaMap.CITY, stage.w, stage.h);
    const seen = new Map();
    for (const r of list) if (r.place && !seen.has(r.place) && GotchaMap.inside(r, GotchaMap.CITY)) seen.set(r.place, { x: stage.x + at.x(r.lon), y: stage.y + at.y(r.lat), name: r.place, size: narrow ? 0.85 : 1.15 });
    const pins = [...seen.values()];
    S.reseed(23);
    const each = narrow ? 170 : 330;
    const pinDots = pins.flatMap((p, i) => S.pin(p.x, p.y, p.size, i * 1.3, each));
    const layer = (part, extra) => ({ ...extra, draw: (g) => { g.translate(stage.x, stage.y); GotchaMap.base(g, at, 'city', part); } });
    const cx = stage.x + at.x(77.59), cy = stage.y + at.y(12.975);
    const room = N - pinDots.length, few = narrow ? 0.55 : 1;
    const dots = S.stipple([
      ground(cx, cy, Math.min(stage.w, stage.h) * 0.56, Math.round(9000 * few)),
      layer('lines', { kind: S.ROAD, p: cx, q: cy, size: 1.7, count: Math.round(13000 * few) }),
      layer('water', { kind: S.WATER, count: Math.round(2600 * few) }),
      layer('parks', { alpha: 0.6, count: Math.round(1600 * few) }),
    ], room, around()).concat(pinDots);
    const others = GotchaMap.areas.filter(([n]) => !seen.has(n)).map(([n, lon, lat]) => [n, stage.x + at.x(lon), stage.y + at.y(lat)]);
    return { dots, tags: name(pins, others) };
  }

  function gemMap() {
    const at = GotchaMap.project(GotchaMap.REGION, stage.w, stage.h);
    const gem = { x: stage.x + at.x(GEM.lon), y: stage.y + at.y(GEM.lat), name: GEM.place, size: narrow ? 1.25 : 1.7 };
    S.reseed(29);
    const ring = S.stipple([{ color: S.RED, kind: S.RING, p: gem.x, q: gem.y, alpha: 0.85, draw: (g) => { g.lineWidth = 2.5; g.beginPath(); g.ellipse(gem.x, gem.y, 20, 9, 0, 0, 7); g.stroke(); } }], 260, around());
    const pinDots = S.pin(gem.x, gem.y, gem.size, 0, 620);
    const outings = GotchaMap.outings.map(([n, lon, lat]) => [n, stage.x + at.x(lon), stage.y + at.y(lat)]);
    const cx = stage.x + at.x(77.59), cy = stage.y + at.y(12.975), few = narrow ? 0.55 : 1;
    const lines = { kind: S.ROAD, p: cx, q: cy, size: 1.7, count: Math.round(9000 * few), draw: (g) => { g.translate(stage.x, stage.y); GotchaMap.base(g, at, 'region', 'lines'); } };
    // The other places for a weekend, each a small round knot of dots.
    const spots = outings.flatMap(([, x, y]) => Array.from({ length: 46 }, (_, i) => {
      const r = 5.5 * Math.sqrt((i + 0.5) / 46), a = i * 2.39996;
      return [x + Math.cos(a) * r, y + Math.sin(a) * r, S.INK, 1, S.STILL, 0, 0, 1.6];
    }));
    const dots = S.stipple([ground(cx, cy, Math.min(stage.w, stage.h) * 0.5, Math.round(7000 * few)), lines], N - ring.length - pinDots.length - spots.length, around()).concat(spots, ring, pinDots);
    const others = [['Bengaluru', stage.x + at.x(77.555), stage.y + at.y(12.97)], ...outings.map(([n, x, y]) => [n, x + 11, y])];
    return { dots, tags: name([gem], others) };
  }

  /** What a search looks like: pins when the matches have places, else the word. */
  function answer(hit) {
    if (hit.reels.some((r) => r.place && GotchaMap.inside(r, GotchaMap.CITY))) return cityMap(hit.reels);
    S.reseed(37);
    const word = { count: Math.round(N * 0.3), size: 1.8, draw: (g) => {
      g.textAlign = 'center'; g.textBaseline = 'middle';
      let size = stage.h * 0.3;
      g.font = `800 ${size}px ${DISPLAY}`;
      size *= Math.min(1, (stage.w * 0.94) / g.measureText(hit.word).width);
      g.font = `800 ${size}px ${DISPLAY}`;
      g.fillText(hit.word, stage.x + stage.w / 2, stage.y + stage.h / 2);
    } };
    return { dots: S.stipple([word], N, around()) };
  }

  /* ---------- the pile: a cluster of dots per save, stacked by month ---------- */
  function heap() {
    const left = narrow ? 14 : W * 0.34, width = W - left - (narrow ? 14 : 60);
    const base = H - 74, col = width / MONTHS.length, across = narrow ? 1 : 2;
    const nav = document.querySelector('.bar').offsetHeight, words = document.querySelector('.source');
    const room = base - nav - (narrow ? words.offsetTop + words.offsetHeight + 56 : 180);
    const rows = Math.max(1, ...MONTHS.map((_, m) => Math.ceil(reels.filter((r) => r.month === m).length / across)));
    const size = Math.max(9, Math.min(col * (narrow ? 0.62 : 0.4), 58, room / rows - 6));
    const fill = MONTHS.map(() => 0);
    pile = reels.map((r) => {
      const i = fill[r.month]++;
      return { r, x: left + r.month * col + (col - across * (size + 8) + 8) / 2 + (i % across) * (size + 8) + size / 2, y: base - Math.floor(i / across) * (size + 8) - size / 2, rad: size / 2 };
    });
    S.reseed(43);
    const dots = [];
    pile.forEach((d, order) => {
      // Enough for grain; more would close up into a flat disc.
      const each = Math.min(Math.floor(N / pile.length), Math.round(d.rad * d.rad * 0.7));
      for (let i = 0; i < each; i++) {
        const r = Math.sqrt((i + 0.5) / each), a = i * 2.39996;
        const core = d.r.place && r < 0.36;
        const jx = (S.rand() - 0.5) * 2.4, jy = (S.rand() - 0.5) * 2.4;
        dots.push([d.x + Math.cos(a) * r * d.rad + jx, d.y + Math.sin(a) * r * d.rad + jy, core ? S.RED : S.WHITE, core ? 1 : 0.25 + 0.75 * r * r * r, S.PILE, order, 0, core ? 2.2 : 1.2 + S.rand()]);
      }
    });
    while (dots.length < N) dots.push([left, base, S.WHITE, 0, S.STILL, 0, 0, 1]);

    const out = MONTHS.map((m, i) => ({ cls: 'month', text: narrow ? m.slice(0, 3) : m, x: left + i * col + col / 2, y: base + 10 }));
    const pinned = pile.findIndex((d) => d.r.place), latest = [pile.length - 1, 'Latest'];
    const landmarks = pinned === 0 ? [[0, 'First save and first pin'], latest] : [[0, 'First save'], [pinned, 'First pin'], latest];
    const top = base - Math.max(...fill.map((n) => Math.ceil(n / across))) * (size + 8) - 22;
    measure.font = `14px ${BODY}`;
    landmarks.forEach(([i, text], n) => {
      const d = pile[i], y = top - (landmarks.length - 1 - n) * 22;
      const roof = Math.min(...pile.filter((o) => Math.abs(o.x - d.x) < 1).map((o) => o.y - o.rad));
      out.push({ cls: 'leader', x: d.x, y: y + 6, height: Math.max(0, roof - y - 12), after: i });
      out.push({ cls: 'mark-name', text, x: Math.min(d.x - 4, W - measure.measureText(text).width - 12), y: y - 14, after: i });
    });
    return { dots, tags: out };
  }

  const BUILD = {
    feed, food: () => cityMap(newestFood), gem: gemMap, pile: heap,
    'falls-reel': () => inReel('waterfall'), falls: () => open('waterfall'),
    'momo-reel': () => inReel('momo'), momo: () => open('momo'),
    'sun-reel': () => inReel('sunrise'), sunrise: () => open('sunrise'),
  };

  function ensure(slot) {
    if (built[slot]) return;
    const made = slot >= SLOT['ask-a'] ? answer(asked) : BUILD[NAMES[slot]]();
    field.set(slot, S.pack(made.dots));
    marks[slot] = made.tags || [];
    built[slot] = true;
  }

  // The rest are drawn while nothing else is happening, so no section has to wait.
  let queue = 0;
  function prepare() {
    clearTimeout(queue);
    const next = Object.keys(BUILD).map((n) => SLOT[n]).find((s) => !built[s]);
    if (field && next !== undefined) queue = setTimeout(() => { if (mix >= 1) ensure(next); prepare(); }, 90);
  }

  /* ---------- words that sit on the picture ---------- */
  let showing = -1, revealed = -1;
  function label(slot) {
    if (slot === showing) return;
    showing = slot;
    tags.classList.remove('on');
    if (slot < 0) return;
    tags.replaceChildren(...(marks[slot] || []).map((t) => {
      const node = document.createElement('span');
      node.className = `tag ${t.cls}`;
      node.textContent = t.text || '';
      node.style.transform = `translate(${Math.round(t.x)}px, ${Math.round(t.y)}px)`;
      if (t.height !== undefined) node.style.height = `${t.height}px`;
      if (t.after !== undefined) node.dataset.after = t.after;
      return node;
    }));
    void tags.offsetWidth; // so that the fade starts from nothing
    tags.classList.add('on');
    revealed = -1;
  }
  function reveal() { // landmarks appear as their reel lands
    if (showing !== SLOT.pile) return;
    const n = Math.floor(poured);
    if (n === revealed) return;
    revealed = n;
    for (const node of tags.querySelectorAll('[data-after]')) node.hidden = n <= +node.dataset.after;
  }

  /* ---------- the loop ---------- */
  const sections = [...document.querySelectorAll('[data-scene]')];
  let anchors = [];
  function measureSections() {
    anchors = [];
    for (const s of sections) {
      const top = s.getBoundingClientRect().top + scrollY, run = Math.max(0, s.offsetHeight - H);
      const [first, second] = s.dataset.scene.split(' ');
      anchors.push({ at: top - H * 0.45, slot: SLOT[first] });
      if (second) anchors.push({ at: top + run * 0.42, slot: SLOT[second] });
    }
  }
  function wanted() {
    let found = anchors[0];
    for (const a of anchors) if (scrollY >= a.at) found = a;
    return found.slot === SLOT.feed && asked ? askSlot : found.slot;
  }

  function wake() {
    if (running || !field || covered) return;
    running = true;
    last = performance.now();
    requestAnimationFrame(tick);
  }

  function tick(now) {
    if (!field) { running = false; return; }
    const gap = now - last, dt = Math.min(0.05, gap / 1000);
    last = now;
    const calm = still.matches && paused; // reduced motion, and Play not pressed

    const want = wanted();
    if (want !== to) {
      if (mix >= 1) { ensure(want); from = to; to = want; mix = 0; }
      else if (want === from) { ensure(want); [from, to] = [to, from]; mix = 1 - mix; } // turn back; ensure, since a new question may have replaced it
    }
    // A shape change takes 1.7s; hurry if the reader has already moved on.
    mix = calm ? 1 : Math.min(1, mix + (dt / 1.7) * (want !== to ? 3 : 1));

    if (!paused) time = (time + dt) % 3600;
    const ease = 1 - Math.exp(-dt * 9);
    pointer.x += (pointer.tx - pointer.x) * ease;
    pointer.y += (pointer.ty - pointer.y) * ease;
    pointer.strength += ((calm ? 0 : pointer.on) - pointer.strength) * ease;
    const full = progress * 1.08 * reels.length;
    poured = calm ? full : poured + (full - poured) * (1 - Math.exp(-dt * 6));

    field.draw({ from, to, mix, time, pile: poured, stage, pointer });
    label(mix > 0.82 ? to : -1);
    reveal();

    // A slow machine gets fewer pixels rather than a stuttering page.
    slow = gap > 26 ? slow + 1 : Math.max(0, slow - 2);
    if (slow > 40 && dpr > 1) { dpr = 1; field.resize(W, H, dpr); slow = 0; }

    const settling = mix < 1 || want !== to || Math.abs(full - poured) > 0.01 || Math.abs(pointer.on - pointer.strength) > 0.01;
    if (!covered && (!paused || settling)) requestAnimationFrame(tick);
    else running = false;
  }

  function rgb(name) {
    const g = document.createElement('canvas').getContext('2d');
    g.fillStyle = token(name);
    g.fillRect(0, 0, 1, 1);
    return [...g.getImageData(0, 0, 1, 1).data].slice(0, 3).map((v) => v / 255);
  }

  function layout() {
    W = innerWidth; H = innerHeight;
    narrow = W < 900;
    dpr = Math.min(devicePixelRatio || 1, 1.75);
    const nav = document.querySelector('.bar').offsetHeight;
    const words = Math.max(...[...document.querySelectorAll('.pin .copy')].map((c) => c.offsetHeight));
    stage = narrow
      ? { x: 18, y: nav + 46, w: W - 36, h: Math.max(150, H - nav - words - 70) }
      : { x: W > 1440 ? W / 2 + 30 : W * 0.5, y: nav + 26, w: Math.min(W * 0.455, 660), h: H - nav - 64 };
    built = []; marks = []; places = {}; showing = -2;
    measureSections();
    const count = 2048 * (W < 600 ? 10 : 19); // a tablet has room for them all
    if (!field || count !== N) { field?.free(); N = count; field = GotchaField.create(canvas, N, NAMES.length); }
    if (!field) return;
    field.colors(['--color-accent', '--color-ink', '--color-pin', '--color-stem', '--color-accent-ink'].map(rgb));
    field.resize(W, H, dpr);
    const want = wanted();
    ensure(want);
    from = to = want; mix = 1;
    prepare();
    wake();
  }

  /* ---------- the page drives the dots ---------- */
  const links = [...document.querySelectorAll('.bar nav a')];
  const library = document.querySelector('.library'), track = document.querySelector('.pile-track');
  const count = document.querySelector('.count'), when = document.querySelector('.when');
  const tip = document.querySelector('.tip'), hold = document.querySelector('.hold');

  function onScroll() {
    let current = sections[0];
    for (const s of sections) if (s.getBoundingClientRect().top <= innerHeight * 0.55) current = s;
    const lib = library.getBoundingClientRect(), t = track.getBoundingClientRect();
    covered = lib.top <= 0 && lib.bottom >= innerHeight;
    tags.hidden = covered;
    progress = clamp(-t.top / Math.max(1, t.height - innerHeight));
    const shown = Math.min(reels.length, Math.floor(progress * 1.08 * reels.length));
    count.textContent = `${shown} ${shown === 1 ? 'reel' : 'reels'} kept`;
    when.textContent = `By ${MONTHS[reels[Math.max(0, shown - 1)].month]} 2026`;
    for (const l of links) l.setAttribute('aria-current', String(l.hash === `#${current.dataset.nav || ''}`));
    hold.hidden = lib.top <= innerHeight * 0.55; // nothing moves under the list or the pile
    tip.hidden = true;
    wake();
  }

  /* ---------- asking, the way the bot answers ---------- */
  const form = document.querySelector('.ask'), input = form.querySelector('input');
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
    const text = input.value.trim() || input.placeholder;
    input.value = text;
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
    if (!field) return;
    // Draw into the slot that is not on screen, so the change can flow.
    askSlot = to === SLOT['ask-a'] ? SLOT['ask-b'] : SLOT['ask-a'];
    built[askSlot] = false;
    if (narrow) { // the answers made the words taller, so the picture moves too
      layout();
      if (asked) { ensure(SLOT.feed); from = SLOT.feed; mix = 0; }
    }
    wake();
  });

  hold.textContent = paused ? 'Play' : 'Pause';
  hold.addEventListener('click', () => { paused = !paused; hold.textContent = paused ? 'Play' : 'Pause'; wake(); });
  document.querySelector('.show-all').addEventListener('click', (e) => { document.querySelector('.kept').classList.add('all'); e.target.parentElement.hidden = true; measureSections(); onScroll(); });

  function tell(e) {
    const d = to === SLOT.pile && pile.find((d, i) => i < poured && Math.hypot(e.clientX - d.x, e.clientY - d.y) <= d.rad + 3);
    tip.hidden = !d;
    if (d) { tip.textContent = `${d.r.title}. ${d.r.meta}`; tip.style.transform = `translate(${Math.max(8, Math.min(e.clientX + 14, W - 296))}px, ${e.clientY - 64}px)`; }
  }
  addEventListener('pointermove', (e) => {
    if (e.pointerType === 'touch') return;
    if (pointer.x < -900) { pointer.x = e.clientX; pointer.y = e.clientY; }
    pointer.tx = e.clientX; pointer.ty = e.clientY; pointer.on = 1;
    tell(e);
    wake();
  }, { passive: true });
  addEventListener('click', (e) => { if (!e.target.closest('a, button, input')) tell(e); });
  document.addEventListener('pointerleave', () => { pointer.on = 0; wake(); });
  for (const link of document.querySelectorAll('a[data-ask]')) link.addEventListener('click', () => setTimeout(() => input.focus({ preventScroll: true })));

  let queued = false;
  addEventListener('scroll', () => {
    if (queued) return;
    queued = true;
    requestAnimationFrame(() => { queued = false; onScroll(); });
  }, { passive: true });
  let resizing;
  addEventListener('resize', () => {
    clearTimeout(resizing);
    resizing = setTimeout(() => {
      // A phone's address bar sliding away is not a new screen.
      if (innerWidth === W && Math.abs(innerHeight - H) < 120) { H = innerHeight; if (field) field.resize(W, H, dpr); wake(); }
      else layout();
      onScroll();
    }, 160);
  });
  still.addEventListener('change', () => { paused = still.matches; hold.textContent = paused ? 'Play' : 'Pause'; wake(); });
  canvas.addEventListener('webglcontextlost', (e) => { e.preventDefault(); field = null; });
  canvas.addEventListener('webglcontextrestored', () => layout());

  Promise.all([document.fonts.load(`800 48px ${DISPLAY}`), document.fonts.load(`600 15px ${BODY}`), document.fonts.ready]).catch(() => {}).then(() => {
    layout();
    onScroll();
  });
})();
