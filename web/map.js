/* A rough Bengaluru, drawn from our own approximate coordinates, and red pins.
   Good enough to find your way around a list of saved places; not for navigation. */
const GotchaMap = (() => {
  const CITY = { west: 77.43, east: 77.81, south: 12.82, north: 13.15 };
  const REGION = { west: 77.05, east: 78.05, south: 12.62, north: 13.50 };

  const boundary = [[77.54, 13.11], [77.62, 13.13], [77.66, 13.08], [77.72, 13.07], [77.76, 13.02], [77.78, 12.97], [77.74, 12.93], [77.73, 12.88], [77.68, 12.84], [77.62, 12.86], [77.56, 12.85], [77.51, 12.88], [77.47, 12.93], [77.46, 12.98], [77.47, 13.04], [77.50, 13.09], [77.54, 13.11]];
  const ringRoad = [[77.592, 13.036], [77.620, 13.044], [77.645, 13.036], [77.695, 13.000], [77.701, 12.956], [77.680, 12.926], [77.623, 12.917], [77.585, 12.908], [77.555, 12.917], [77.522, 12.943], [77.512, 12.962], [77.516, 12.985], [77.540, 13.030], [77.556, 13.042], [77.592, 13.036]];
  const roads = [
    [[77.590, 12.985], [77.592, 13.036], [77.596, 13.100], [77.630, 13.180]],
    [[77.572, 12.990], [77.540, 13.030], [77.500, 13.060], [77.440, 13.100]],
    [[77.571, 12.965], [77.522, 12.943], [77.480, 12.915], [77.420, 12.875]],
    [[77.600, 12.962], [77.623, 12.917], [77.645, 12.885], [77.672, 12.825]],
    [[77.620, 12.978], [77.660, 12.996], [77.695, 13.000], [77.750, 13.012], [77.810, 13.045]],
    [[77.608, 12.970], [77.648, 12.959], [77.701, 12.956], [77.760, 12.966]],
    [[77.600, 12.945], [77.600, 12.908], [77.596, 12.870], [77.590, 12.815]],
    [[77.572, 12.940], [77.562, 12.910], [77.548, 12.870], [77.532, 12.820]],
    [[77.571, 12.977], [77.607, 12.975], [77.640, 12.978]],
  ];
  // lon, lat, half width and half height in degrees
  const lakes = [[77.621, 12.983, 0.006, 0.005], [77.592, 13.049, 0.007, 0.006], [77.668, 12.933, 0.016, 0.008], [77.746, 12.940, 0.012, 0.007], [77.573, 13.010, 0.004, 0.004], [77.617, 12.905, 0.006, 0.006]];
  const parks = [[77.594, 12.976, 0.008, 0.007], [77.585, 12.949, 0.008, 0.007]];
  const areas = [['Majestic', 77.548, 12.983], ['Indiranagar', 77.640, 12.986], ['Koramangala', 77.628, 12.929], ['Jayanagar', 77.578, 12.918], ['Whitefield', 77.738, 12.978], ['Malleshwaram', 77.556, 13.012], ['Electronic City', 77.640, 12.835]];
  // Ways out of town, for the wide view.
  const highways = [
    [[77.592, 13.036], [77.60, 13.18], [77.66, 13.30], [77.70, 13.43]],
    [[77.540, 13.030], [77.47, 13.09], [77.39, 13.22], [77.51, 13.38], [77.52, 13.46]],
    [[77.522, 12.943], [77.42, 12.86], [77.28, 12.72], [77.16, 12.66]],
    [[77.516, 12.975], [77.40, 12.97], [77.30, 12.93], [77.22, 12.90]],
    [[77.695, 13.000], [77.80, 13.07], [77.93, 13.12], [78.03, 13.14]],
    [[77.645, 12.885], [77.72, 12.79], [77.82, 12.70]],
  ];
  const outings = [['Nandi Hills', 77.683, 13.370], ['Savandurga', 77.295, 12.919], ['Ramanagara', 77.285, 12.722], ['Bannerghatta', 77.578, 12.800]];

  const inside = (p, box) => p.lon >= box.west && p.lon <= box.east && p.lat >= box.south && p.lat <= box.north;

  /** Longitude and latitude to pixels, keeping the shape true at 13 degrees north. */
  function project(box, width, height) {
    const k = 0.974;
    const scale = Math.min(width / ((box.east - box.west) * k), height / (box.north - box.south));
    const left = (width - (box.east - box.west) * k * scale) / 2;
    const top = (height - (box.north - box.south) * scale) / 2;
    return { x: (lon) => left + (lon - box.west) * k * scale, y: (lat) => top + (box.north - lat) * scale, scale };
  }

  function line(g, at, points) {
    g.beginPath();
    points.forEach(([lon, lat], i) => (i ? g.lineTo(at.x(lon), at.y(lat)) : g.moveTo(at.x(lon), at.y(lat))));
    g.stroke();
  }

  /** The city or its surroundings, as lines a dot sampler or a canvas can use.
      `g` supplies the colour; weight is carried by alpha. `part` picks "lines",
      "water" or "parks"; without it everything is drawn. */
  function base(g, at, view, part) {
    g.save();
    g.lineCap = g.lineJoin = 'round';
    if (!part || part === 'lines') {
      g.lineWidth = 2.5;
      g.globalAlpha = 0.55; line(g, at, boundary);
      g.globalAlpha = 0.9; line(g, at, ringRoad);
      g.globalAlpha = 0.45; g.lineWidth = 2;
      for (const road of view === 'region' ? highways : roads) line(g, at, road);
    }
    if (view === 'city') {
      for (const [list, alpha, tilt, name] of [[lakes, 1, -0.4, 'water'], [parks, 0.3, 0.3, 'parks']]) {
        if (part && part !== name) continue;
        g.globalAlpha = alpha;
        for (const [lon, lat, rx, ry] of list) { g.beginPath(); g.ellipse(at.x(lon), at.y(lat), rx * at.scale, ry * at.scale, tilt, 0, 7); g.fill(); }
      }
    }
    g.restore();
  }

  /** A pin made of dots: a red head on a black needle. (x, y) is its point. */
  function pin(ctx, x, y, size, red, black) {
    const dot = (px, py, r, colour) => { ctx.fillStyle = colour; ctx.beginPath(); ctx.arc(px, py, r, 0, 7); ctx.fill(); };
    ctx.save();
    ctx.globalAlpha *= 0.25;
    for (let i = 0; i < 16; i++) {
      const r = Math.sqrt((i + 0.5) / 16), a = i * 2.39996;
      dot(x + Math.cos(a) * r * 7 * size, y + Math.sin(a) * r * 2.2 * size, 0.9 * size, black);
    }
    ctx.globalAlpha /= 0.25;
    for (let i = 0; i < 10; i++) dot(x + (i % 2 ? 0.5 : -0.5) * size, y - i * 1.6 * size, 1.15 * size, black);
    for (let i = 0; i < 62; i++) { // a sunflower of dots, darker to the lower right
      const r = 8.4 * size * Math.sqrt((i + 0.5) / 62), a = i * 2.39996;
      const light = ((Math.cos(a) + Math.sin(a)) * r) / (8.4 * size);
      dot(x + Math.cos(a) * r, y - 22 * size + Math.sin(a) * r, (1.05 + light * 0.22) * size, light > 1.05 ? black : red);
    }
    ctx.restore();
  }

  return { CITY, REGION, areas, outings, inside, project, base, pin };
})();
