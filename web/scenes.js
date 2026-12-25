/* Our drawings, and the stippling that turns them into dots. Places are drawn
   in a box 100 wide and 125 tall; opacity in a drawing is dot density. */
const GotchaScenes = (() => {
  const BLUE = 0, INK = 1, RED = 2, BLACK = 3, WHITE = 4;
  const STILL = 0, FALL = 1, STEAM = 2, WATER = 3, SPRAY = 4, RAYS = 5, CLOUD = 6, PIN = 7, ROAD = 8, RING = 9, FEED = 10, BIRD = 11, PROGRESS = 12, PILE = 13, THROWN = 14, HELD = 15, WALL = 16, TWINKLE = 17;
  const TAU = Math.PI * 2;
  const mask = (a) => `rgba(0, 0, 0, ${a})`;

  let seed = 11;
  const rand = () => ((seed = (seed * 16807) % 2147483647) / 2147483647);
  const reseed = (n) => { seed = n; };

  const CELL = 2;
  const off = document.createElement('canvas');
  const pen = off.getContext('2d', { willReadFrequently: true });

  function raster(layer, bounds) {
    const w = Math.ceil(bounds.w / CELL), h = Math.ceil(bounds.h / CELL);
    if (off.width !== w || off.height !== h) { off.width = w; off.height = h; }
    pen.setTransform(1, 0, 0, 1, 0, 0);
    pen.clearRect(0, 0, w, h);
    pen.setTransform(1 / CELL, 0, 0, 1 / CELL, -bounds.x / CELL, -bounds.y / CELL);
    pen.globalCompositeOperation = 'source-over';
    pen.globalAlpha = 1;
    pen.fillStyle = pen.strokeStyle = mask(1);
    pen.lineCap = pen.lineJoin = 'round';
    layer.draw(pen);
    const pixels = pen.getImageData(0, 0, w, h).data;
    const density = new Uint8Array(w * h);
    let sum = 0;
    for (let i = 0; i < density.length; i++) sum += density[i] = pixels[i * 4 + 3];
    return { density, w, h, sum: sum / 255 };
  }

  /** Error diffusion: `quota` dots, spread as evenly as the tone allows. */
  function spread(image, quota, bounds, emit) {
    const { density, w, h, sum } = image;
    if (!sum || quota <= 0) return;
    const scale = quota / sum / 255;
    let row = new Float32Array(w + 2), next = new Float32Array(w + 2), made = 0;
    for (let j = 0; j < h && made < quota; j++) {
      const forward = j % 2 === 0;
      for (let s = 0; s < w && made < quota; s++) {
        const i = forward ? s : w - 1 - s, d = density[j * w + i];
        if (d < 6) continue;
        let v = d * scale + row[i + 1];
        while (v >= 0.35 + rand() * 0.3 && made < quota) {
          emit(bounds.x + (i + 0.5 + (rand() - 0.5) * 0.9) * CELL, bounds.y + (j + 0.5 + (rand() - 0.5) * 0.9) * CELL);
          v -= 1; made++;
        }
        const step = forward ? 1 : -1;
        row[i + 1 + step] += v * 0.44;
        next[i + 1 - step] += v * 0.19;
        next[i + 1] += v * 0.31;
        next[i + 1 + step] += v * 0.06;
      }
      [row, next] = [next, row];
      next.fill(0);
    }
  }

  const morton = (x, y) => {
    const part = (v) => {
      v = (v | (v << 8)) & 0x00ff00ff;
      v = (v | (v << 4)) & 0x0f0f0f0f;
      v = (v | (v << 2)) & 0x33333333;
      return (v | (v << 1)) & 0x55555555;
    };
    return (part(Math.max(0, x | 0) >> 2) | (part(Math.max(0, y | 0) >> 2) << 1)) >>> 0;
  };

  /**
   * Exactly `count` dots for the layers. A dot is
   * [x, y, colour, opacity, motion, p, q, size]. Neighbours on screen get
   * neighbouring numbers, so a change of shape flows instead of scattering.
   */
  function stipple(layers, count, bounds) {
    const images = layers.map((l) => raster(l, bounds));
    let rest = count, weight = 0;
    layers.forEach((l, n) => {
      if (l.count) rest -= Math.min(rest, l.count);
      else weight += images[n].sum * (l.weight ?? 1);
    });
    const dots = [];
    layers.forEach((l, n) => {
      const quota = l.count ?? Math.floor((rest * images[n].sum * (l.weight ?? 1)) / (weight || 1));
      spread(images[n], Math.min(quota, count - dots.length), bounds, (x, y) => dots.push([
        x, y, l.color ?? BLUE, (l.alpha ?? 1) * (0.72 + 0.28 * rand()),
        l.kind ?? STILL, l.p ?? 0, l.q ?? 0, (l.size ?? 1.7) * (0.75 + 0.5 * rand()),
      ]));
    });
    dots.sort((a, b) => morton(a[0], a[1]) - morton(b[0], b[1]));
    // Spares wait out of sight where another dot is.
    while (dots.length < count) {
      const other = dots.length ? dots[Math.floor(rand() * dots.length)] : [bounds.x, bounds.y];
      dots.push([other[0], other[1], BLUE, 0, STILL, 0, 0, 1]);
    }
    return dots;
  }

  function pack(dots) {
    const a = new Float32Array(dots.length * 4), b = new Float32Array(dots.length * 4);
    dots.forEach((d, i) => {
      a[i * 4] = d[0]; a[i * 4 + 1] = d[1]; a[i * 4 + 2] = d[2]; a[i * 4 + 3] = d[3];
      b[i * 4] = d[4]; b[i * 4 + 1] = d[5]; b[i * 4 + 2] = d[6]; b[i * 4 + 3] = d[7];
    });
    return { a, b };
  }

  // A motion's two settings move with the drawing.
  const settings = {
    [FALL]: ['y', 'len'], [STEAM]: ['y', 'len'], [FEED]: ['y', 'len'],
    [RAYS]: ['x', 'y'], [ROAD]: ['x', 'y'], [RING]: ['x', 'y'],
    [CLOUD]: ['x', 'len'], [PROGRESS]: ['x', 'len'], [BIRD]: ['x', 'raw'],
  };
  function moved(kind, p, q, ox, oy, k) {
    const as = { x: (v) => ox + v * k, y: (v) => oy + v * k, len: (v) => v * k, raw: (v) => v };
    const [first, second] = settings[kind] || ['raw', 'raw'];
    return [as[first](p || 0), as[second](q || 0)];
  }

  /** Layers drawn in a 100-wide box, placed with its corner at ox, oy. */
  function place(layers, ox, oy, k) {
    return layers.map((l) => {
      const [p, q] = moved(l.kind ?? STILL, l.p, l.q, ox, oy, k);
      return { ...l, p, q, draw: (g) => { g.save(); g.translate(ox, oy); g.scale(k, k); l.draw(g); g.restore(); } };
    });
  }

  /** The same dots, shrunk into a smaller box: how a place sits inside a reel. */
  function shrink(dots, from, to) {
    const k = to.k / from.k;
    return dots.map((d) => {
      const x = to.x + (d[0] - from.x) * k, y = to.y + (d[1] - from.y) * k;
      const [p, q] = moved(d[4], d[5], d[6], to.x - from.x * k, to.y - from.y * k, k);
      return [x, y, d[2], d[3], d[4], p, q, d[7] * 0.85];
    });
  }

  const poly = (g, points, close = true) => {
    g.beginPath();
    points.forEach(([x, y], i) => (i ? g.lineTo(x, y) : g.moveTo(x, y)));
    if (close) g.closePath();
  };
  const oval = (g, x, y, rx, ry) => { g.beginPath(); g.ellipse(x, y, rx, ry, 0, 0, TAU); };
  const shade = (g, x0, y0, x1, y1, ...stops) => {
    const f = g.createLinearGradient(x0, y0, x1, y1);
    stops.forEach((a, i) => f.addColorStop(i / (stops.length - 1), mask(a)));
    return f;
  };
  const glow = (g, x, y, r0, r1, ...stops) => {
    const f = g.createRadialGradient(x, y, r0, x, y, r1);
    stops.forEach((a, i) => f.addColorStop(i / (stops.length - 1), mask(a)));
    return f;
  };
  const erase = (g, shape) => { g.save(); g.globalCompositeOperation = 'destination-out'; g.fillStyle = mask(1); shape(); g.fill(); g.restore(); };

  const leftCliff = [[-2, 16], [8, 11], [19, 13], [27, 19], [39, 23], [36, 31], [39, 40], [35, 52], [37, 63], [33, 74], [34, 86], [24, 95], [-2, 101]];
  const rightCliff = [[102, 7], [88, 11], [77, 9], [69, 18], [61, 23], [64, 35], [61, 45], [66, 58], [63, 70], [67, 80], [66, 93], [80, 99], [102, 98]];
  const fallShape = [[39, 23], [61, 23], [62, 60], [63, 95], [37, 95], [38, 60]];

  function rock(g, points, x0, x1) {
    g.fillStyle = shade(g, x0, 40, x1, 60, 0.95, 0.55, 0.22);
    poly(g, points); g.fill();
    reseed(points.length * 97);
    g.lineWidth = 0.7;
    for (let i = 0; i < 46; i++) { // ledges
      const x = x0 + rand() * (x1 - x0), y = 14 + rand() * 80, len = 3 + rand() * 9;
      g.save(); poly(g, points); g.clip();
      g.strokeStyle = mask(0.9); g.beginPath(); g.moveTo(x, y); g.lineTo(x + len * 0.3, y + len); g.stroke();
      g.restore();
    }
    g.lineWidth = 1.1; g.strokeStyle = mask(1); poly(g, points, false); g.stroke();
  }

  const waterfall = () => [
    { color: INK, weight: 0.75, draw: (g) => { rock(g, leftCliff, -2, 40); rock(g, rightCliff, 102, 60); } },
    { color: BLUE, weight: 0.8, draw: (g) => { // trees along the top
      reseed(41);
      for (const [x, y, r] of [[4, 11, 6], [12, 9, 4.5], [20, 13, 4], [29, 18, 3], [96, 6, 6.5], [87, 8, 5], [79, 8, 4], [72, 15, 3.5]]) {
        for (let i = 0; i < 7; i++) { g.fillStyle = glow(g, x, y, 0, r, 0.9, 0.35); oval(g, x + (rand() - 0.5) * r * 1.4, y + (rand() - 0.6) * r, r * 0.55, r * 0.5); g.fill(); }
      }
    } },
    { color: BLUE, kind: FALL, p: 23, q: 73, weight: 2.1, size: 1.8, draw: (g) => {
      reseed(7);
      g.save(); poly(g, fallShape); g.clip();
      g.fillStyle = mask(0.13); g.fillRect(20, 20, 60, 80);
      for (let i = 0; i < 64; i++) {
        const u = rand(), top = 38 + u * 24, x = top + (u - 0.5) * 24 * rand(), y = 23 + rand() * 62, len = 8 + rand() * 24;
        g.strokeStyle = mask(0.25 + rand() * 0.75); g.lineWidth = 0.35 + rand() * 1.2;
        g.beginPath(); g.moveTo(top + (x - top) * 0.3, y); g.quadraticCurveTo(x, y + len * 0.5, x + (u - 0.5) * 6, y + len); g.stroke();
      }
      g.restore();
    } },
    { color: BLUE, draw: (g) => { g.lineWidth = 1.4; g.beginPath(); g.moveTo(38, 23); g.quadraticCurveTo(50, 21, 62, 24); g.stroke(); } },
    { color: BLUE, kind: SPRAY, weight: 1.3, alpha: 0.8, draw: (g) => {
      for (const [x, y, r] of [[50, 95, 21], [37, 96, 11], [65, 95, 12]]) { g.save(); g.translate(x, y); g.scale(1, 0.42); g.fillStyle = glow(g, 0, 0, 0, r, 0.6, 0.25, 0); oval(g, 0, 0, r, r); g.fill(); g.restore(); }
    } },
    { color: BLUE, kind: WATER, draw: (g) => {
      reseed(19);
      for (let i = 0; i < 46; i++) {
        const y = 99 + Math.pow(rand(), 1.2) * 25, x = 50 + (rand() - 0.5) * (50 + (y - 99) * 3), len = 5 + rand() * 16;
        g.strokeStyle = mask(0.35 + rand() * 0.65); g.lineWidth = 0.8;
        g.beginPath(); g.moveTo(x - len / 2, y); g.lineTo(x + len / 2, y); g.stroke();
      }
    } },
    { color: INK, draw: (g) => { // boulders
      for (const [x, y, rx, ry] of [[14, 107, 11, 6], [25, 112, 6, 3.5], [85, 106, 12, 7], [74, 111, 5, 3]]) { g.fillStyle = shade(g, x, y - ry, x, y + ry, 0.95, 0.3); oval(g, x, y, rx, ry); g.fill(); }
    } },
    { color: BLACK, size: 1.6, weight: 2.2, draw: (g) => {
      oval(g, 85, 92.6, 1.7, 1.7); g.fill();
      g.lineWidth = 1.7; g.beginPath(); g.moveTo(85, 95); g.lineTo(85, 100); g.moveTo(85, 100); g.lineTo(82.6, 101.5); g.moveTo(85, 100); g.lineTo(87.5, 101.5); g.moveTo(85, 96); g.lineTo(88, 93); g.stroke();
    } },
  ];

  const momos = [[31, 73, 12], [52, 68, 12.5], [73, 72, 12], [24, 88, 12], [47, 91, 13], [70, 87, 12.5]];
  function dumpling(g, x, y, r) {
    g.beginPath();
    g.moveTo(x - r, y + r * 0.1);
    g.bezierCurveTo(x - r * 0.95, y - r * 0.6, x - r * 0.35, y - r * 0.75, x, y - r);
    g.bezierCurveTo(x + r * 0.35, y - r * 0.75, x + r * 0.95, y - r * 0.6, x + r, y + r * 0.1);
    g.bezierCurveTo(x + r * 0.8, y + r * 0.55, x - r * 0.8, y + r * 0.55, x - r, y + r * 0.1);
    g.closePath();
  }

  const momo = () => [
    { color: BLUE, weight: 0.7, draw: (g) => {
      g.fillStyle = glow(g, 50, 84, 20, 49, 0.05, 0.1, 0.34); oval(g, 50, 84, 48, 27); g.fill();
      g.lineWidth = 1.5; oval(g, 50, 84, 48, 27); g.stroke();
      g.lineWidth = 0.9; g.strokeStyle = mask(0.8); oval(g, 50, 83.5, 41, 22); g.stroke();
      for (const [x, y, r] of momos) erase(g, () => dumpling(g, x, y, r));
    } },
    { color: INK, weight: 1.9, draw: (g) => {
      for (const [x, y, r] of momos) {
        erase(g, () => dumpling(g, x, y, r + 0.8));
        g.fillStyle = shade(g, x, y - r, x, y + r * 0.6, 0.06, 0.06, 0.5);
        dumpling(g, x, y, r); g.fill();
        g.save(); dumpling(g, x, y, r); g.clip();
        g.fillStyle = glow(g, x - r * 0.45, y - r * 0.45, 0, r * 1.7, 0, 0.04, 0.6); g.fillRect(x - r, y - r, r * 2, r * 2);
        g.restore();
        g.lineWidth = 0.75; g.strokeStyle = mask(1); dumpling(g, x, y, r); g.stroke();
        for (let i = -3; i <= 3; i++) { // pleats into the knot
          g.lineWidth = 0.55; g.beginPath(); g.moveTo(x + i * r * 0.22, y - r * 0.18 + Math.abs(i) * r * 0.05);
          g.quadraticCurveTo(x + i * r * 0.17, y - r * 0.68, x + i * r * 0.04, y - r * 0.94); g.stroke();
        }
        oval(g, x, y - r * 0.99, r * 0.13, r * 0.1); g.fill();
      }
    } },
    { color: INK, draw: (g) => { // chutney, and chopsticks
      g.fillStyle = glow(g, 84, 53, 1, 12, 0.95, 0.75); oval(g, 84, 53, 11, 5.2); g.fill();
      g.lineWidth = 1.1; oval(g, 84, 53, 13.5, 7); g.stroke();
      g.beginPath(); g.moveTo(70.5, 53); g.bezierCurveTo(72, 67, 96, 67, 97.5, 53); g.stroke();
      g.lineWidth = 1.7; g.beginPath(); g.moveTo(2, 112); g.lineTo(46, 121); g.moveTo(4, 118); g.lineTo(50, 124); g.stroke();
    } },
    { color: BLUE, kind: STEAM, p: 60, q: 55, alpha: 0.9, weight: 1.6, size: 1.6, draw: (g) => {
      for (const [x, lean] of [[33, -1], [51, 1], [67, -1]]) {
        g.strokeStyle = mask(0.6); g.lineWidth = 3.2;
        g.beginPath(); g.moveTo(x + lean, 60); g.lineTo(x + lean, 5); g.stroke();
      }
    } },
  ];

  const far = [[-2, 70], [12, 60], [25, 68], [38, 62], [50, 71], [64, 60], [79, 51], [90, 63], [102, 58]];
  const mid = [[-2, 90], [16, 77], [33, 86], [48, 90], [66, 78], [84, 89], [102, 82]];
  const near = [[-2, 108], [18, 97], [36, 104], [56, 90], [70, 97], [86, 110], [102, 103]];
  const below = (g, ridge) => poly(g, [...ridge, [102, 126], [-2, 126]]);

  const sunrise = () => [
    { color: BLUE, weight: 1.15, draw: (g) => {
      g.fillStyle = glow(g, 50, 60, 0, 24, 1, 0.85, 0.42); oval(g, 50, 60, 23, 23); g.fill();
      erase(g, () => below(g, far));
      for (let y = 57; y < 72; y += 3.6) erase(g, () => poly(g, [[20, y], [80, y], [80, y + 1.1], [20, y + 1.1]]));
    } },
    { color: BLUE, kind: RAYS, p: 50, q: 60, alpha: 0.85, weight: 1.5, draw: (g) => {
      for (let i = 0; i <= 18; i++) {
        const a = Math.PI + (i / 18) * Math.PI, far2 = i % 2 ? 40 : 52;
        g.lineWidth = i % 2 ? 0.7 : 1.1; g.setLineDash([3.5, 3]);
        g.beginPath(); g.moveTo(50 + Math.cos(a) * 28, 60 + Math.sin(a) * 28); g.lineTo(50 + Math.cos(a) * far2, 60 + Math.sin(a) * far2); g.stroke();
      }
      g.setLineDash([]);
    } },
    { color: BLUE, alpha: 0.75, weight: 0.8, draw: (g) => {
      g.fillStyle = shade(g, 0, 52, 0, 92, 0.6, 0.12); below(g, far); g.fill();
      g.lineWidth = 0.8; poly(g, far, false); g.stroke();
      erase(g, () => below(g, mid));
    } },
    { color: BLUE, draw: (g) => {
      g.fillStyle = shade(g, 0, 76, 0, 108, 0.85, 0.18); below(g, mid); g.fill();
      g.lineWidth = 1; poly(g, mid, false); g.stroke();
      erase(g, () => below(g, near));
    } },
    { color: INK, weight: 0.95, draw: (g) => {
      g.fillStyle = shade(g, 0, 92, 0, 126, 1, 0.55, 0.12); below(g, near); g.fill();
      g.lineWidth = 1.2; poly(g, near, false); g.stroke();
      reseed(5);
      for (let i = 0; i < 30; i++) { const x = rand() * 100, y = 112 + rand() * 9; g.fillStyle = mask(0.9); poly(g, [[x, y - 5], [x + 1.6, y], [x - 1.6, y]]); g.fill(); }
    } },
    { color: BLUE, kind: CLOUD, p: -8, q: 116, alpha: 0.7, weight: 1.2, draw: (g) => {
      for (const [x, y, rx, ry] of [[24, 79, 20, 3], [70, 75, 16, 2.4], [52, 95, 24, 3.4], [12, 99, 14, 2.6], [86, 96, 16, 3]]) { g.fillStyle = mask(0.4); oval(g, x, y, rx, ry); g.fill(); }
    } },
    { color: BLACK, size: 1.6, weight: 2.4, draw: (g) => { // person
      oval(g, 56, 81.4, 1.9, 1.9); g.fill();
      g.lineWidth = 2; g.beginPath(); g.moveTo(56, 84); g.lineTo(56, 87); g.moveTo(56, 86.5); g.lineTo(54, 90.5); g.moveTo(56, 86.5); g.lineTo(58, 90); g.stroke();
      g.lineWidth = 0.9; g.beginPath(); g.moveTo(58.6, 84); g.lineTo(60.4, 92); g.stroke();
    } },
    ...[[17, 26, 4.6, 0.4], [29, 18, 3.4, 2.1], [80, 30, 3.8, 4]].map(([x, y, r, beat]) => ({
      color: INK, kind: BIRD, p: x, q: beat, count: 90, draw: (g) => {
        g.lineWidth = 0.9; g.beginPath(); g.moveTo(x - r, y - r * 0.1); g.quadraticCurveTo(x - r * 0.5, y - r * 0.55, x, y); g.quadraticCurveTo(x + r * 0.5, y - r * 0.55, x + r, y - r * 0.1); g.stroke();
      } })),
  ];

  const tiers = [ // a tree's skirts, top first
    [[50, 28], [59, 43], [55, 43], [68, 57], [32, 57], [45, 43], [41, 43]],
    [[50, 45], [62, 63], [56, 63], [76, 80], [24, 80], [44, 63], [38, 63]],
    [[50, 65], [66, 84], [59, 84], [87, 106], [13, 106], [41, 84], [34, 84]],
  ];
  const baubles = [[47, 45], [57, 53], [39, 54], [52, 66], [66, 76], [34, 76], [49, 80], [60, 92], [40, 94], [74, 101], [24, 101], [52, 101]];
  const wire = (i) => { const u = (i + 0.5) / 15; return [u * 100, 5 + Math.sin(((u * 3) % 1) * Math.PI) * 7]; };

  const christmas = () => [
    { color: BLUE, weight: 1.1, draw: (g) => {
      for (const tier of [...tiers].reverse()) {
        erase(g, () => poly(g, tier));
        g.fillStyle = shade(g, 20, 40, 80, 100, 0.3, 0.9); poly(g, tier); g.fill();
        g.lineWidth = 1.1; g.strokeStyle = mask(1); poly(g, tier); g.stroke();
      }
      for (const [x, y] of baubles) erase(g, () => oval(g, x, y, 3.6, 3.6));
    } },
    { color: INK, size: 1.6, weight: 1.5, draw: (g) => { for (const [x, y] of baubles) { g.fillStyle = glow(g, x - 1, y - 1, 0, 3.4, 0.35, 1); oval(g, x, y, 2.4, 2.4); g.fill(); } } },
    { color: INK, draw: (g) => { // trunk, floor and two presents
      g.fillStyle = shade(g, 44, 0, 56, 0, 0.5, 1); g.fillRect(45, 106, 10, 9);
      g.lineWidth = 1; g.beginPath(); g.moveTo(6, 118); g.lineTo(94, 118); g.stroke();
      for (const [x, y, w, h] of [[16, 107, 18, 11], [68, 109, 14, 9]]) {
        erase(g, () => { g.beginPath(); g.rect(x - 1, y - 1, w + 2, h + 2); });
        g.fillStyle = mask(0.25); g.fillRect(x, y, w, h);
        g.lineWidth = 1.1; g.strokeRect(x, y, w, h);
        g.beginPath(); g.moveTo(x + w / 2, y); g.lineTo(x + w / 2, y + h); g.moveTo(x, y + h * 0.42); g.lineTo(x + w, y + h * 0.42); g.stroke();
        oval(g, x + w / 2 - 2.4, y - 1.6, 2.4, 1.5); g.stroke(); oval(g, x + w / 2 + 2.4, y - 1.6, 2.4, 1.5); g.stroke();
      }
    } },
    { color: BLUE, size: 2, weight: 2.2, draw: (g) => { // the star
      poly(g, Array.from({ length: 10 }, (_, i) => { const a = -Math.PI / 2 + (i * Math.PI) / 5, r = i % 2 ? 3.6 : 8.5; return [50 + Math.cos(a) * r, 24 + Math.sin(a) * r]; })); g.fill();
    } },
    { color: BLUE, kind: RAYS, p: 50, q: 24, alpha: 0.8, draw: (g) => {
      g.lineWidth = 0.7; g.setLineDash([2.5, 2.5]);
      for (let i = 0; i < 12; i++) { const a = (i / 12) * TAU + 0.26; g.beginPath(); g.moveTo(50 + Math.cos(a) * 11, 24 + Math.sin(a) * 11); g.lineTo(50 + Math.cos(a) * 20, 24 + Math.sin(a) * 20); g.stroke(); }
      g.setLineDash([]);
    } },
    { color: INK, alpha: 0.6, size: 1.3, draw: (g) => { // the wire the street lights hang from
      g.lineWidth = 0.5; g.beginPath(); for (let u = 0; u <= 100; u++) g.lineTo(u, 5 + Math.sin((((u / 100) * 3) % 1) * Math.PI) * 7); g.stroke();
    } },
    ...[0, 1, 2].map((turn) => ({ color: turn === 1 ? INK : BLUE, kind: TWINKLE, p: turn * 2.1, size: 2, weight: 2.4, draw: (g) => {
      for (let i = turn; i < 15; i += 3) { const [x, y] = wire(i); oval(g, x, y + 3.2, 1.8, 2.5); g.fill(); }
    } })),
  ];

  const mug = (g) => {
    g.beginPath();
    g.moveTo(22, 62); g.lineTo(72, 62); g.lineTo(69, 100);
    g.bezierCurveTo(68, 110, 60, 113, 47, 113); g.bezierCurveTo(34, 113, 26, 110, 25, 100);
    g.closePath();
  };
  const marshmallows = [[37, 61, -0.3], [49, 58, 0.25], [59, 63, -0.1]];

  const cocoa = () => [
    { color: BLUE, weight: 1.1, draw: (g) => {
      g.fillStyle = shade(g, 22, 0, 72, 0, 0.18, 0.3, 0.85); mug(g); g.fill();
      g.lineWidth = 1.5; g.strokeStyle = mask(1); mug(g); g.stroke();
      g.lineWidth = 4.5; g.beginPath(); g.moveTo(71, 70); g.bezierCurveTo(91, 66, 91, 98, 69, 98); g.stroke();
      erase(g, () => { g.beginPath(); g.rect(24, 80, 46, 9); });
      erase(g, () => oval(g, 47, 62, 25, 6.5));
      g.lineWidth = 1.2; g.beginPath(); g.ellipse(47, 113, 40, 7, 0, -0.15, Math.PI + 0.15); g.stroke();
    } },
    { color: INK, weight: 1.6, draw: (g) => { // the chocolate, and the band round the mug
      g.fillStyle = mask(0.9); oval(g, 47, 62, 23, 5.6); g.fill();
      g.lineWidth = 0.9; oval(g, 47, 62, 25.5, 7); g.stroke();
      g.lineWidth = 0.8; g.beginPath(); g.moveTo(24.6, 80); g.lineTo(70.4, 80); g.moveTo(24.8, 89); g.lineTo(69.8, 89); g.stroke();
      for (let x = 29; x < 68; x += 7.5) { poly(g, [[x, 84.5], [x + 2, 82.5], [x + 4, 84.5], [x + 2, 86.5]]); g.fill(); }
      for (const [x, y, lean] of marshmallows) erase(g, () => { g.beginPath(); g.ellipse(x, y, 6.2, 4.8, lean, 0, TAU); });
    } },
    { color: BLUE, draw: (g) => { // marshmallows
      for (const [x, y, lean] of marshmallows) {
        g.save(); g.translate(x, y); g.rotate(lean);
        g.fillStyle = shade(g, -5, -4, 5, 4, 0.05, 0.4); g.beginPath(); g.roundRect(-5, -3.8, 10, 7.6, 2.6); g.fill();
        g.lineWidth = 0.8; g.strokeStyle = mask(1); g.stroke();
        g.restore();
      }
    } },
    { color: INK, draw: (g) => { // a biscuit and a cinnamon stick
      g.fillStyle = glow(g, 83, 108, 1, 9, 0.15, 0.6); oval(g, 85, 110, 9, 6.5); g.fill();
      g.lineWidth = 1; oval(g, 85, 110, 9, 6.5); g.stroke();
      for (const [x, y] of [[82, 108], [87, 111], [86, 107], [81, 112]]) { oval(g, x, y, 1.1, 1.1); g.fill(); }
      g.lineWidth = 3; g.beginPath(); g.moveTo(5, 108); g.lineTo(20, 119); g.stroke();
    } },
    { color: BLUE, kind: STEAM, p: 52, q: 48, alpha: 0.9, weight: 1.7, size: 1.6, draw: (g) => {
      for (const [x, lean] of [[36, -1], [48, 1], [59, -1]]) {
        g.strokeStyle = mask(0.6); g.lineWidth = 3.2;
        g.beginPath(); g.moveTo(x + lean, 52); g.lineTo(x + lean, 6); g.stroke();
      }
    } },
  ];

  const PLACES = { waterfall, momo, christmas, cocoa, sunrise };

  function frame({ x, y, w, h }) {
    const r = w * 0.09, rail = x + w * 0.9, u = w * 0.035;
    return [
      { color: BLUE, weight: 1.4, size: 1.8, draw: (g) => {
        g.lineWidth = 3.2; g.beginPath(); g.roundRect(x, y, w, h, r); g.stroke();
        g.lineWidth = 1; g.strokeStyle = mask(0.45); g.beginPath(); g.roundRect(x - 7, y - 7, w + 14, h + 14, r + 6); g.stroke();
      } },
      { color: INK, size: 1.6, draw: (g) => { // heart, comment, share
        const top = y + h * 0.53;
        g.beginPath(); g.moveTo(rail, top + u * 1.1);
        g.bezierCurveTo(rail - u * 2.1, top - u * 0.4, rail - u * 0.8, top - u * 1.7, rail, top - u * 0.4);
        g.bezierCurveTo(rail + u * 0.8, top - u * 1.7, rail + u * 2.1, top - u * 0.4, rail, top + u * 1.1); g.fill();
        g.lineWidth = 2.4;
        g.beginPath(); g.arc(rail, y + h * 0.62, u * 1.05, 0, TAU); g.stroke();
        poly(g, [[rail - u, y + h * 0.71], [rail + u * 1.2, y + h * 0.695], [rail, y + h * 0.745]]); g.stroke();
        g.beginPath(); g.arc(x + w * 0.11, y + h * 0.875, u * 1.25, 0, TAU); g.fill();
      } },
      { color: BLUE, kind: PROGRESS, p: x + w * 0.07, q: w * 0.86, count: 320, size: 2, draw: (g) => { g.lineWidth = 3; g.beginPath(); g.moveTo(x + w * 0.07, y + h * 0.955); g.lineTo(x + w * 0.93, y + h * 0.955); g.stroke(); } },
    ];
  }

  /** Faint motes around an open place, where the reel's frame used to be. */
  function dust(count, bounds) {
    return Array.from({ length: count }, () => {
      const x = bounds.x + rand() * bounds.w, y = bounds.y + rand() * bounds.h;
      return [x, y, BLUE, rand() < 0.3 ? 0.16 + rand() * 0.2 : 0, SPRAY, 0, 0, 0.8 + rand()];
    });
  }

  /** Two arms and a rounded elbow, centred on x, y. */
  function boomerang(x, y, r) {
    const wing = (g) => {
      g.beginPath();
      g.moveTo(x - r, y + r * 0.42);
      g.bezierCurveTo(x - r * 0.62, y - r * 0.2, x - r * 0.22, y - r * 0.62, x, y - r * 0.62);
      g.bezierCurveTo(x + r * 0.22, y - r * 0.62, x + r * 0.62, y - r * 0.2, x + r, y + r * 0.42);
      g.bezierCurveTo(x + r * 1.04, y + r * 0.6, x + r * 0.82, y + r * 0.7, x + r * 0.68, y + r * 0.55);
      g.bezierCurveTo(x + r * 0.4, y + r * 0.2, x + r * 0.16, y - r * 0.06, x, y - r * 0.06);
      g.bezierCurveTo(x - r * 0.16, y - r * 0.06, x - r * 0.4, y + r * 0.2, x - r * 0.68, y + r * 0.55);
      g.bezierCurveTo(x - r * 0.82, y + r * 0.7, x - r * 1.04, y + r * 0.6, x - r, y + r * 0.42);
      g.closePath();
    };
    const spun = { kind: THROWN, p: x, q: y };
    return [
      { ...spun, color: BLUE, size: 1.9, draw: (g) => { wing(g); g.fillStyle = mask(0.55); g.fill(); } },
      { ...spun, color: INK, weight: 1.6, draw: (g) => { wing(g); g.lineWidth = 3; g.stroke(); for (const side of [-1, 1]) { g.lineWidth = 2; g.beginPath(); g.moveTo(x + side * r * 0.7, y + r * 0.26); g.lineTo(x + side * r * 0.86, y + r * 0.1); g.moveTo(x + side * r * 0.76, y + r * 0.38); g.lineTo(x + side * r * 0.92, y + r * 0.22); g.stroke(); } } },
    ];
  }

  /** Rows of small reels, each dot knowing its row and cell. */
  function wall(count, box, cols, rows) {
    const cw = box.w / cols, ch = box.h / rows;
    const h = Math.min(ch * 0.84, cw * 0.66 / 0.56), w = h * 0.56;
    const each = Math.floor(count / (cols * rows)), play = Math.floor(each * 0.45);
    const dots = [];
    for (let id = 0; id < cols * rows; id++) {
      const row = Math.floor(id / cols), x = box.x + (id % cols + 0.5) * cw, y = box.y + (row + 0.5) * ch;
      for (let i = 0; i < each; i++) {
        let dx, dy, color = INK, alpha = 0.55;
        if (i < play) { // a play triangle
          let a = rand(), b = rand();
          if (a + b > 1) { a = 1 - a; b = 1 - b; }
          dx = w * (-0.16 + 0.4 * b); dy = w * (-0.22 + 0.44 * a + 0.22 * b);
          color = BLUE; alpha = 0.85;
        } else { // the outline, evenly round
          let t = ((i - play) / (each - play)) * 2 * (w + h);
          if (t < w) { dx = t - w / 2; dy = -h / 2; }
          else if ((t -= w) < h) { dx = w / 2; dy = t - h / 2; }
          else if ((t -= h) < w) { dx = w / 2 - t; dy = h / 2; }
          else { dx = -w / 2; dy = h / 2 - (t - w); }
        }
        dots.push([x + dx, y + dy, color, alpha, WALL, row, id, 1.3 + rand() * 0.5]);
      }
    }
    return dots;
  }

  /** A drawn reel, made movable: every dot measured from the reel's centre. */
  function held(dots, cx, cy) {
    return dots.map((d) => {
      let [x, y, color, alpha, kind, p, q, size] = d;
      if (kind === STEAM) { // it curls on the card while open; here it is set once
        const f = Math.max(0, Math.min(1, (p - y) / q));
        x += Math.sin(f * 8.5 + x * 0.013) * q * 0.055 * (0.25 + f);
        alpha *= Math.min(1, f / 0.14) * (1 - f);
      }
      return [x, y, color, alpha, HELD, x - cx, y - cy, size];
    });
  }

  function pin(x, y, size, phase, count) {
    const dots = [], head = Math.round(count * 0.7), stem = Math.round(count * 0.2);
    const radius = 9 * size, cy = y - 25 * size;
    for (let i = 0; i < head; i++) { // a sunflower of dots, darker to the lower right
      const r = radius * Math.sqrt((i + 0.5) / head), a = i * 2.39996;
      const light = ((Math.cos(a) + Math.sin(a)) * r) / radius; // -1.4 lit, 1.4 shaded
      dots.push([x + Math.cos(a) * r, cy + Math.sin(a) * r, light > 1.05 ? BLACK : RED, 1, PIN, phase, 0, (1.85 + light * 0.4) * size]);
    }
    for (let i = 0; i < stem; i++) dots.push([x + (i % 2 ? 0.65 : -0.65) * size, cy + radius + ((i + 0.5) / stem) * (25 * size - radius), BLACK, 1, PIN, phase, 0, 2 * size]);
    while (dots.length < count) { // the shadow stays on the ground
      const r = Math.sqrt(rand()), a = rand() * TAU;
      dots.push([x + Math.cos(a) * r * 8 * size, y + Math.sin(a) * r * 2.4 * size, BLACK, 0.25, STILL, 0, 0, 1.5]);
    }
    return dots;
  }

  return { BLUE, INK, RED, BLACK, WHITE, STILL, WATER, RING, ROAD, FEED, PILE, PLACES, stipple, pack, place, shrink, frame, dust, pin, boomerang, wall, held, rand, reseed, mask };
})();
