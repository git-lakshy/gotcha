const say = (status, body) => Response.json(body, { status });
const PAGES = ['p', 'reel', 'reels', 'tv', 'stories', 'explore', 'share', 'accounts'];
const EMAIL = /^[a-z0-9._%+-]+@[a-z0-9-]+(\.[a-z0-9-]+)+$/;
const USERNAME = /^(?!\.)(?!.*\.\.)[a-z0-9._]{1,30}(?<!\.)$/;

/** An email address, or a username from "@Name", "name" or a link to the profile. */
function contact(raw) {
  if (typeof raw !== 'string' || raw.length > 254) return null;
  const text = raw.trim().toLowerCase();
  if (EMAIL.test(text)) return text;
  const name = text.replace(/^(https?:\/\/)?(www\.)?instagram\.com\//, '').replace(/^@/, '').replace(/[/?#].*$/, '');
  return USERNAME.test(name) && !PAGES.includes(name) ? name : null;
}

export default {
  async fetch(request, env) {
    if (new URL(request.url).pathname !== '/waitlist') return say(404, { error: 'not found' });
    if (request.method !== 'POST') return say(405, { error: 'post only' });
    if (!request.headers.get('content-type')?.startsWith('application/json')) return say(415, { error: 'json only' });
    // One person or one home network, so that nobody can use up the turns of others.
    const ip = request.headers.get('cf-connecting-ip') ?? '';
    const { success } = await env.LIMIT.limit({ key: ip.includes(':') ? ip.split(':', 4).join(':') : ip });
    if (!success) return say(429, { error: 'too many at once' });
    const text = await request.text();
    if (text.length > 1024) return say(413, { error: 'too big' });
    let who = null;
    try { who = contact(JSON.parse(text).contact); } catch {}
    if (!who) return say(400, { error: 'not a username or an email' });

    const now = Math.floor(Date.now() / 1000);
    const { recent, total } = await env.DB.prepare(
      'SELECT COUNT(CASE WHEN added_at > ?1 THEN 1 END) AS recent, COUNT(*) AS total FROM waitlist',
    ).bind(now - 60).first();
    if (recent >= 300) return say(429, { error: 'too many at once' });
    if (total >= 100000) return say(503, { error: 'the list is full' });
    // The answer does not tell who was on the list before.
    await env.DB.prepare('INSERT OR IGNORE INTO waitlist (contact, added_at) VALUES (?1, ?2)').bind(who, now).run();
    return say(200, { joined: true });
  },
};
