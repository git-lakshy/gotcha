/* The private library. Everything shown comes from /app/api, asked for with the
   token in the link the bot sent. All text goes in as text, never as HTML. */
(() => {
  const $ = (selector) => document.querySelector(selector);
  const gate = $('.gate'), library = $('.library'), status = $('.status'), cards = $('.cards');
  const more = $('.more'), form = $('.ask'), field = form.querySelector('input'), chips = $('.chips');
  const map = $('.map'), mapNote = $('.map-note'), pinned = $('.pinned');
  const style = getComputedStyle(document.documentElement);
  const token = (name) => style.getPropertyValue(name).trim();

  // Take the token out of the address bar, so it is not copied or bookmarked.
  const KEY = 'gotcha-session';
  const fresh = new URLSearchParams(location.hash.slice(1)).get('k');
  if (fresh) {
    try { sessionStorage.setItem(KEY, fresh); } catch { /* private mode: keep it in memory only */ }
    history.replaceState(null, '', location.pathname);
  }
  let session = fresh;
  try { session ||= sessionStorage.getItem(KEY); } catch { /* as above */ }

  let category = '', query = '', offset = 0, asked = 0, places = [], picked = null, shown = [];
  const PAGE = 24;

  class Expired extends Error {}

  async function api(path, options = {}) {
    const response = await fetch(`app/api/${path}`, {
      ...options,
      headers: { authorization: `Bearer ${session}`, ...(options.body ? { 'content-type': 'application/json' } : {}) },
      cache: 'no-store',
    });
    if (response.status === 401) throw new Expired();
    if (!response.ok) throw new Error(`request failed: ${response.status}`);
    return response;
  }

  function stop(message, retry = false) {
    library.hidden = true;
    gate.hidden = false;
    $('.gate-text').textContent = message;
    $('.retry').hidden = !retry;
  }

  function fail(error) {
    if (error instanceof Expired) {
      try { sessionStorage.removeItem(KEY); } catch { /* nothing stored */ }
      stop('This link has expired. Send “web” to the bot for a new one.');
    } else {
      status.textContent = 'That did not work. Check your connection and try again.';
    }
  }

  const element = (tag, className, text) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  };

  const day = new Intl.DateTimeFormat(undefined, { day: 'numeric', month: 'short' });

  /* ---------- thumbnails, fetched with the token as they come into view ---------- */
  // A few at a time: the server limits how many requests it runs at once.
  const waiting = [];
  let fetching = 0;
  function drain() {
    while (fetching < 4 && waiting.length) {
      const img = waiting.shift();
      if (!img.isConnected) continue;
      fetching += 1;
      api(`reels/${img.dataset.id}/thumb`)
        .then((r) => r.blob())
        .then((blob) => {
          if (!img.isConnected) return;
          img.addEventListener('load', () => URL.revokeObjectURL(img.src), { once: true });
          img.src = URL.createObjectURL(blob);
        })
        .catch(() => img.remove()) // the flat card stands in
        .finally(() => { fetching -= 1; drain(); });
    }
  }

  const pictures = new IntersectionObserver((entries) => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue;
      pictures.unobserve(entry.target);
      waiting.push(entry.target);
    }
    drain();
  }, { rootMargin: '300px' });

  function card(reel, categories) {
    const item = element('li', 'card');
    if (reel.thumb) {
      const img = element('img');
      img.alt = '';
      img.dataset.id = reel.id;
      item.append(img);
      pictures.observe(img);
    }
    const rail = element('div', 'rail');
    if (reel.link) {
      const open = element('a', '', 'Open');
      open.href = reel.link;
      open.target = '_blank';
      open.rel = 'noopener noreferrer';
      open.setAttribute('aria-label', `Open reel ${reel.id} on Instagram`);
      rail.append(open);
    }
    const move = element('select');
    move.setAttribute('aria-label', `Category of reel ${reel.id}`);
    for (const name of categories) {
      const option = element('option', '', name);
      option.value = name;
      option.selected = name === reel.category;
      move.append(option);
    }
    move.addEventListener('change', async () => {
      move.disabled = true;
      try {
        await api(`reels/${reel.id}`, { method: 'PATCH', body: JSON.stringify({ category: move.value }) });
        reel.category = move.value;
        status.textContent = `#${reel.id} is now ${move.value}.`;
        if (category && category !== move.value) {
          item.remove();
          offset -= 1;
        }
        loadPlaces().catch(fail);
      } catch (error) {
        move.value = reel.category;
        fail(error);
      } finally {
        move.disabled = false;
      }
    });
    const remove = element('button', '', 'Delete');
    remove.type = 'button';
    remove.setAttribute('aria-label', `Delete reel ${reel.id}`);
    remove.addEventListener('click', async () => {
      if (!confirm(`Delete #${reel.id} for good? This cannot be undone.`)) return;
      remove.disabled = true;
      try {
        await api(`reels/${reel.id}`, { method: 'DELETE' });
        item.remove();
        offset -= 1;
        status.textContent = `Deleted #${reel.id}.`;
        loadPlaces().catch(fail);
      } catch (error) {
        remove.disabled = false;
        fail(error);
      }
    });
    rail.append(move, remove);

    const shade = element('div', 'shade');
    const where = [...new Set(reel.places.map((p) => p.city || p.name))].slice(0, 2).join(', ');
    shade.append(
      element('span', 'title', reel.title),
      element('span', 'where', [where, day.format(reel.saved_at * 1000), `#${reel.id}`].filter(Boolean).join(', ')),
    );
    item.append(rail, shade);
    return item;
  }

  let categories = [];

  async function loadReels(append = false) {
    const ticket = ++asked;
    if (!append) offset = 0;
    const params = new URLSearchParams();
    if (query) params.set('q', query);
    if (category) params.set('category', category);
    if (offset) params.set('offset', offset);
    status.textContent = 'Looking…';
    const data = await (await api(`reels?${params}`)).json();
    if (ticket !== asked) return; // a newer question has been asked
    const items = data.reels.map((r) => card(r, categories));
    if (append) cards.append(...items); else cards.replaceChildren(...items);
    offset += data.reels.length;
    more.hidden = !data.more || Boolean(query);
    const total = cards.children.length;
    status.textContent = !total
      ? (query || category ? 'Nothing kept under that. Try fewer words.' : 'Nothing saved yet. Forward a reel to the bot.')
      : query && data.more ? `Showing the best ${PAGE}. Add words to narrow it down.` : `${total} ${total === 1 ? 'reel' : 'reels'} shown.`;
  }

  /* ---------- the map ---------- */
  function drawMap() {
    const box = map.getBoundingClientRect();
    if (!box.width) return;
    const dpr = Math.min(devicePixelRatio || 1, 2);
    map.width = box.width * dpr;
    map.height = box.height * dpr;
    const ctx = map.getContext('2d');
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    const inCity = places.filter((p) => GotchaMap.inside(p, GotchaMap.CITY));
    const city = !places.length || inCity.length * 2 >= places.length;
    const visible = city ? inCity : places;
    let view = GotchaMap.CITY;
    if (!city) { // mostly elsewhere: fit the places themselves
      const lats = places.map((p) => p.lat), lons = places.map((p) => p.lon);
      const pad = Math.max(0.05, (Math.max(...lats) - Math.min(...lats)) * 0.15, (Math.max(...lons) - Math.min(...lons)) * 0.15);
      view = { west: Math.min(...lons) - pad, east: Math.max(...lons) + pad, south: Math.min(...lats) - pad, north: Math.max(...lats) + pad };
    }
    const at = GotchaMap.project(view, box.width, box.height);
    const blue = token('--color-accent');
    if (city) { // draw the city, then redraw it as dots
      ctx.fillStyle = ctx.strokeStyle = blue;
      GotchaMap.base(ctx, at, 'city');
      const source = ctx.getImageData(0, 0, map.width, map.height).data;
      ctx.clearRect(0, 0, box.width, box.height);
      ctx.fillStyle = blue;
      for (let y = 0; y < box.height; y += 3.5) for (let x = 0; x < box.width; x += 3.5) {
        const alpha = source[(Math.floor(y * dpr) * map.width + Math.floor(x * dpr)) * 4 + 3];
        if (alpha > 30) { ctx.globalAlpha = Math.max(0.35, alpha / 255); ctx.fillRect(x, y, 2, 2); }
      }
      ctx.globalAlpha = 1;
      ctx.fillStyle = token('--color-muted');
      ctx.font = `13px ${token('--font-body')}`;
      for (const [name, lon, lat] of GotchaMap.areas) {
        const x = at.x(lon) + 4, y = at.y(lat), end = x + ctx.measureText(name).width;
        // A name under a pin is unreadable, and the list below has it anyway.
        const covered = visible.some((p) => at.x(p.lon) > x - 14 && at.x(p.lon) < end + 14 && at.y(p.lat) > y - 16 && at.y(p.lat) < y + 34);
        if (!covered) ctx.fillText(name, x, y);
      }
    }
    shown = visible.map((p) => ({ p, x: at.x(p.lon), y: at.y(p.lat) }));
    const ordered = [...shown].sort((a, b) => (a.p === picked) - (b.p === picked));
    for (const s of ordered) GotchaMap.pin(ctx, s.x, s.y, s.p === picked ? 1.35 : 0.85, token('--color-pin'), token('--color-stem'));
    const outside = places.length - visible.length;
    mapNote.textContent = !places.length ? 'No places found yet.' : outside ? `Rough map. ${outside} more outside Bengaluru, listed below.` : 'Rough map. Pick a pin.';
  }

  function listPlaces() {
    pinned.replaceChildren(...places.map((p) => {
      const item = element('li');
      const button = element('button', '', p.city ? `${p.name}, ${p.city}` : p.name);
      button.type = 'button';
      button.setAttribute('aria-pressed', String(p === picked));
      button.addEventListener('click', () => pick(p));
      item.append(button);
      if (p === picked && p.link) {
        const open = element('a', '', 'Open the reel');
        open.href = p.link;
        open.target = '_blank';
        open.rel = 'noopener noreferrer';
        item.append(element('div', 'meta', p.title), open);
      }
      return item;
    }));
  }

  function pick(place) {
    picked = place;
    listPlaces();
    drawMap();
    pinned.querySelector('[aria-pressed="true"]')?.scrollIntoView({ block: 'nearest' });
  }

  map.addEventListener('click', (e) => {
    const box = map.getBoundingClientRect();
    const x = e.clientX - box.left, y = e.clientY - box.top;
    let best = null, distance = 26;
    for (const s of shown) {
      const d = Math.hypot(s.x - x, s.y - 20 - y);
      if (d < distance) { best = s.p; distance = d; }
    }
    if (best) pick(best);
  });

  let placing = 0;
  async function loadPlaces() {
    const ticket = ++placing;
    const params = category ? `?category=${encodeURIComponent(category)}` : '';
    const data = await (await api(`places${params}`)).json();
    if (ticket !== placing) return;
    places = data.places;
    picked = null;
    listPlaces();
    drawMap();
  }

  /* ---------- controls ---------- */
  let typing;
  field.addEventListener('input', () => {
    clearTimeout(typing);
    typing = setTimeout(() => { query = field.value.trim(); loadReels().catch(fail); }, 350);
  });
  form.addEventListener('submit', (e) => {
    e.preventDefault();
    clearTimeout(typing);
    query = field.value.trim();
    loadReels().catch(fail);
  });
  more.querySelector('button').addEventListener('click', (e) => {
    e.target.disabled = true;
    loadReels(true).catch(fail).finally(() => { e.target.disabled = false; });
  });
  let resizing;
  addEventListener('resize', () => { clearTimeout(resizing); resizing = setTimeout(drawMap, 150); });

  function chip(name, label) {
    const button = element('button', '', label);
    button.type = 'button';
    button.setAttribute('aria-pressed', String(name === category));
    button.addEventListener('click', () => {
      category = name;
      for (const other of chips.children) other.setAttribute('aria-pressed', String(other === button));
      Promise.all([loadReels(), loadPlaces()]).catch(fail);
    });
    return button;
  }

  async function start() {
    if (!session) return stop('This page opens from a link. Send “web” to the bot to get one.');
    gate.hidden = true;
    try {
      const me = await (await api('me')).json();
      categories = me.categories;
      $('.expires').textContent = `Link works until ${new Intl.DateTimeFormat(undefined, { weekday: 'short', hour: 'numeric', minute: '2-digit' }).format(me.expires_at * 1000)}`;
      chips.replaceChildren(chip('', 'All'), ...categories.map((name) => chip(name, name)));
      library.hidden = false;
      await Promise.all([loadReels(), loadPlaces()]);
    } catch (error) {
      if (error instanceof Expired) fail(error);
      else stop('Your library could not be loaded.', true);
    }
  }

  $('.retry').addEventListener('click', start);
  addEventListener('hashchange', () => { if (location.hash.startsWith('#k=')) location.reload(); });
  start();
})();
