/* Which shape the dots take as the page scrolls. The page reads without it. */
(() => {
  const S = GotchaScenes;
  const canvas = document.querySelector('canvas.field');
  const tags = document.querySelector('.tags');
  const still = matchMedia('(prefers-reduced-motion: reduce)');
  const style = getComputedStyle(document.documentElement);
  const token = (name) => style.getPropertyValue(name).trim();
  const DISPLAY = token('--font-display'), BODY = token('--font-body');
  const clamp = (v) => Math.min(1, Math.max(0, v));

  const reels = [...document.querySelectorAll('.kept li')].map((li) => ({
    title: li.querySelector('.title').textContent,
    meta: li.querySelector('.meta').textContent,
    cat: li.dataset.cat, month: +li.dataset.month, place: li.dataset.place || '',
    lat: +li.dataset.lat || 0, lon: +li.dataset.lon || 0,
  })).reverse(); // oldest first, the order they were saved
  const MONTHS = ['July', 'August', 'September', 'October', 'November', 'December'];
  const newestFood = reels.filter((r) => r.cat === 'food' && r.place).slice(-5).reverse();
  const CAPTIONS = { momo: 'these momos, trust me', christmas: 'go after dark', sunrise: '4 am start, worth it' };

  const NAMES = ['feed', 'momo-reel', 'momo', 'xmas-reel', 'christmas', 'sun-reel', 'sunrise', 'food'];
  const SHOWN = ['momo', 'christmas', 'sunrise']; // the other places play on the waitlist page
  const SLOT = Object.fromEntries(NAMES.map((n, i) => [n, i]));

  let W = 0, H = 0, N = 0, dpr = 1, narrow = false, stage, field = null;
  let built = [], marks = [], places = {};
  let from = 0, to = 0, mix = 1, time = 2;
  let covered = false;
  const { soft, small } = GotchaField.device();
  let paused = still.matches || soft, running = false, last = 0, slow = 0;
  const pointer = { x: -999, y: -999, strength: 0, tx: -999, ty: -999, on: 0 };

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

  function feed() {
    const cols = stage.w < 520 ? 2 : 3, gap = 22;
    const fw = Math.min(stage.w / (cols + 0.45), 196), fh = fw * 1.62;
    const apart = Math.min((stage.w - cols * fw) / (cols - 1), 44);
    const left = stage.x + (stage.w - cols * fw - (cols - 1) * apart) / 2;
    const each = Math.ceil(stage.h / (fh + gap)) + 1, period = each * (fh + gap);
    const names = SHOWN;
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

  const measure = document.createElement('canvas').getContext('2d');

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

  // The footer's little pictures, drawn in a 100 by 178 card: one for each sort of thing people keep.
  const line = (g, ...p) => { g.beginPath(); g.moveTo(p[0], p[1]); for (let i = 2; i < p.length; i += 2) g.lineTo(p[i], p[i + 1]); g.stroke(); };
  const disc = (g, x, y, r, fill = true) => { g.beginPath(); g.arc(x, y, r, 0, 7); g[fill ? 'fill' : 'stroke'](); };
  const MINIS = [
    (g) => { g.beginPath(); g.moveTo(20, 92); g.arc(50, 92, 30, Math.PI, 0, true); g.fill(); line(g, 40, 70, 46, 56, 40, 42); line(g, 58, 70, 64, 56, 58, 42); line(g, 56, 90, 86, 50); }, // noodles
    (g) => { g.fillRect(28, 80, 36, 42); disc(g, 66, 96, 12, false); line(g, 38, 68, 44, 56, 38, 46); line(g, 52, 68, 58, 56, 52, 46); line(g, 20, 130, 76, 130); }, // coffee
    (g) => { disc(g, 28, 108, 18, false); disc(g, 74, 108, 18, false); line(g, 28, 108, 44, 80, 66, 80, 74, 108, 50, 108, 44, 80); line(g, 66, 80, 60, 68, 70, 66); }, // bicycle
    (g) => { g.fillRect(22, 112, 58, 14); g.strokeRect(28, 94, 52, 14); g.fillRect(20, 76, 50, 14); line(g, 34, 66, 66, 56); }, // books
    (g) => { g.beginPath(); g.moveTo(4, 130); g.lineTo(38, 68); g.lineTo(56, 100); g.lineTo(70, 82); g.lineTo(96, 130); g.fill(); disc(g, 70, 48, 11); }, // hills
    (g) => { line(g, 50, 134, 50, 70); for (const [x, y] of [[34, 86], [66, 74], [38, 58], [62, 100], [50, 48]]) disc(g, x, y, 13); g.fillRect(34, 128, 32, 12); }, // plant
    (g) => { g.fillRect(12, 80, 14, 40); g.fillRect(74, 80, 14, 40); g.fillRect(28, 90, 8, 20); g.fillRect(64, 90, 8, 20); line(g, 34, 100, 66, 100); }, // weights
    (g) => { g.strokeRect(20, 70, 60, 50); disc(g, 50, 95, 15, false); disc(g, 50, 95, 6); g.fillRect(28, 62, 18, 8); disc(g, 72, 78, 3); }, // camera
    (g) => { disc(g, 34, 118, 12); disc(g, 70, 108, 12); line(g, 45, 118, 45, 62, 81, 52, 81, 108); line(g, 45, 76, 81, 66); }, // music
    (g) => { line(g, 32, 82, 36, 58, 46, 70, 54, 70, 64, 58, 68, 82); disc(g, 50, 90, 20); disc(g, 50, 124, 16); line(g, 64, 130, 84, 118, 80, 100); }, // a cat
    (g) => { g.beginPath(); g.arc(50, 96, 34, Math.PI, 0); g.fill(); line(g, 50, 96, 50, 134); line(g, 50, 134, 40, 130); for (const x of [26, 50, 74]) line(g, x, 42, x - 5, 54); }, // rain
    (g) => { g.strokeRect(16, 64, 68, 66); line(g, 16, 82, 84, 82); line(g, 32, 56, 32, 70); line(g, 68, 56, 68, 70); for (let i = 0; i < 6; i++) disc(g, 30 + (i % 3) * 20, 96 + Math.floor(i / 3) * 18, 4.5); }, // plans
  ];
  const ART = [
    ...SHOWN.map((n) => () => S.PLACES[n]()),
    ...MINIS.map((draw) => () => [{ color: S.BLUE, draw: (g) => { g.lineWidth = 5; draw(g); } }]),
  ];
  const shuffle = (list) => { const a = [...list]; for (let i = a.length - 1; i > 0; i--) { const j = Math.floor(Math.random() * (i + 1)); [a[i], a[j]] = [a[j], a[i]]; } return a; };
  // Dealt once a visit: every picture comes up before any repeats.
  const dealt = [];
  while (dealt.length < reels.length) dealt.push(...shuffle(ART.map((_, i) => i)));

  /** The footer: two shelves of kept reels, sliding opposite ways. */
  function shelf() {
    const wide = innerWidth, w = wide < 600 ? 72 : 108, h = w * 16 / 9, gap = wide < 600 ? 10 : 18;
    const scale = Math.min(devicePixelRatio || 1, 1.5);
    const paper = token('--color-accent-ink'), pale = token('--color-paper-2'), blue = token('--color-accent'), deep = token('--color-accent-deep');
    S.reseed(43);
    const art = ART.map((layers, n) => S.stipple(
      S.place(layers(), w * 0.06, n < SHOWN.length ? h * 0.18 : 0, (w * 0.88) / 100),
      Math.round(w * w * 0.28), { x: 0, y: 0, w, h }));
    const half = Math.ceil(reels.length / 2);
    document.querySelectorAll('.shelf canvas').forEach((el, row) => {
      const set = reels.map((r, i) => ({ r, i })).slice(row * half, (row + 1) * half);
      const run = set.length * (w + gap), times = Math.ceil(wide / run);
      const width = run * times * 2;
      el.width = width * scale; el.height = h * scale;
      el.style.width = `${width}px`; el.style.height = `${h}px`;
      el.style.animationDuration = `${(run * times) / 22}s`;
      const g = el.getContext('2d');
      g.scale(scale, scale);
      for (let c = 0; c < set.length * times * 2; c++) {
        const { r, i } = set[c % set.length], x = c * (w + gap), tone = (i * 7 + row) % 5;
        g.globalAlpha = 1;
        g.fillStyle = tone === 0 ? deep : tone === 1 ? pale : paper;
        g.beginPath(); g.roundRect(x, 0, w, h, w * 0.12); g.fill();
        for (const [dx, dy, color, alpha] of art[dealt[i]]) {
          g.globalAlpha = alpha;
          g.fillStyle = tone === 0 ? paper : color === S.INK ? token('--color-ink') : blue;
          g.fillRect(x + dx - 0.7, dy - 0.7, 1.4, 1.4);
        }
        g.globalAlpha = 1;
        g.fillStyle = tone === 0 ? paper : blue;
        g.fillRect(x + w * 0.1, h * 0.87, w * 0.55, 3); g.fillRect(x + w * 0.1, h * 0.92, w * 0.38, 3);
        if (r.place) { g.fillStyle = token('--color-pin'); disc(g, x + w * 0.82, h * 0.09, w * 0.07); }
      }
    });
  }

  const BUILD = {
    feed, food: () => cityMap(newestFood),
    'momo-reel': () => inReel('momo'), momo: () => open('momo'),
    'xmas-reel': () => inReel('christmas'), christmas: () => open('christmas'),
    'sun-reel': () => inReel('sunrise'), sunrise: () => open('sunrise'),
  };

  function ensure(slot) {
    if (built[slot]) return;
    const made = BUILD[NAMES[slot]]();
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

  let showing = -1;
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
      return node;
    }));
    void tags.offsetWidth; // so that the fade starts from nothing
    tags.classList.add('on');
  }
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
    return found.slot;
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
    const calm = (still.matches || soft) && paused; // held still until Play is pressed

    const want = wanted();
    if (want !== to) {
      if (mix >= 1) { ensure(want); from = to; to = want; mix = 0; }
      else if (want === from) { [from, to] = [to, from]; mix = 1 - mix; } // turn back
    }
    // A shape change takes 1.7s, 0.7 on a phone; hurry if the reader has already moved on.
    mix = calm ? 1 : Math.min(1, mix + (dt / (narrow ? 0.7 : 1.7)) * (want !== to ? 3 : 1));

    if (!paused) time = (time + dt) % 3600;
    const ease = 1 - Math.exp(-dt * 9);
    pointer.x += (pointer.tx - pointer.x) * ease;
    pointer.y += (pointer.ty - pointer.y) * ease;
    pointer.strength += ((calm ? 0 : pointer.on) - pointer.strength) * ease;
    field.draw({ from, to, mix, time, pile: 0, stage, pointer, snap: narrow });
    label(mix > 0.82 ? to : -1);

    // A slow machine gets fewer pixels rather than a stuttering page.
    slow = gap > 26 ? slow + 1 : Math.max(0, slow - 2);
    if (slow > 40 && dpr > 1) { dpr = 1; field.resize(W, H, dpr); slow = 0; }

    const settling = mix < 1 || want !== to || Math.abs(pointer.on - pointer.strength) > 0.01;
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
    dpr = soft ? 1 : Math.min(devicePixelRatio || 1, narrow ? 1.5 : 1.75);
    const nav = document.querySelector('.bar').offsetHeight;
    const words = Math.max(...[...document.querySelectorAll('.pin .copy')].map((c) => c.offsetHeight));
    stage = narrow
      ? { x: 18, y: nav + 46, w: W - 36, h: Math.max(150, H - nav - words - 70) }
      : { x: W > 1440 ? W / 2 + 30 : W * 0.5, y: nav + 26, w: Math.min(W * 0.455, 660), h: H - nav - 64 };
    built = []; marks = []; places = {}; showing = -2;
    shelf();
    measureSections();
    const count = 2048 * (W < 600 ? (small ? 6 : 9) : small ? 10 : 19); // a tablet has room for them all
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

  const links = [...document.querySelectorAll('.bar nav a')];
  const library = document.querySelector('.library'), hold = document.querySelector('.hold');
  document.querySelector('.count').textContent = `${reels.length} reels saved and counting`;

  function onScroll() {
    let current = sections[0];
    for (const s of sections) if (s.getBoundingClientRect().top <= innerHeight * 0.55) current = s;
    const lib = library.getBoundingClientRect();
    covered = lib.top <= 0; // the list and the footer below it are solid
    tags.hidden = covered;
    for (const l of links) l.setAttribute('aria-current', String(l.hash === `#${current.dataset.nav || ''}`));
    hold.hidden = lib.top <= innerHeight * 0.55; // nothing moves under the list or the footer
    wake();
  }

  hold.textContent = paused ? 'Play' : 'Pause';
  hold.addEventListener('click', () => { paused = !paused; hold.textContent = paused ? 'Play' : 'Pause'; wake(); });
  addEventListener('pointermove', (e) => {
    if (e.pointerType === 'touch') return;
    if (pointer.x < -900) { pointer.x = e.clientX; pointer.y = e.clientY; }
    pointer.tx = e.clientX; pointer.ty = e.clientY; pointer.on = 1;
    wake();
  }, { passive: true });
  document.addEventListener('pointerleave', () => { pointer.on = 0; wake(); });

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
