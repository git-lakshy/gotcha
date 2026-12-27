/* The dot field. Every shape is stored once in two textures; the graphics card
   moves, morphs and animates the dots, so a frame costs the processor a few
   numbers and one draw call. */
const GotchaField = (() => {
  const WIDE = 2048; // texture width; the dot count must be a multiple of it

  /* Texture A: x, y, colour, opacity. Texture B: motion, two settings, size. */
  const VERTEX = `#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D u_a, u_b;
uniform int u_count, u_from, u_to;
uniform float u_mix, u_time, u_dpr, u_pile, u_alive, u_snap;
uniform vec2 u_view;
uniform vec4 u_stage;
uniform vec3 u_pointer;
uniform vec3 u_colors[6];
uniform vec4 u_throw; // the boomerang: centre, size, turn
uniform vec3 u_held;  // the carried reel: centre and size, 1 is full
uniform vec4 u_wall;  // left, width, columns, the lost cell
uniform vec4 u_show;  // shuffle in cells, blinking share, found, others dimmed
out vec3 v_color;
out float v_alpha, v_size;

struct Dot { vec2 p; vec3 c; float a; float s; };

Dot state(int slot, float seed) {
  int i = slot * u_count + gl_VertexID;
  ivec2 at = ivec2(i % ${WIDE}, i / ${WIDE});
  vec4 A = texelFetch(u_a, at, 0), B = texelFetch(u_b, at, 0);
  Dot d = Dot(A.xy, u_colors[int(A.z + 0.5)], A.w, B.w);
  int kind = int(B.x + 0.5);
  float p = B.y, q = B.z, t = u_time;

  if (kind == 1) { // falling water: top p, height q
    float f = fract((d.p.y - p) / q + t * (0.20 + 0.09 * seed));
    d.p.y = p + f * q;
    d.p.x += sin(d.p.y * 0.05 + t * 2.3 + seed * 6.28) * 1.7;
    d.a *= smoothstep(0.0, 0.07, f) * (1.0 - smoothstep(0.9, 1.0, f));
  } else if (kind == 2) { // steam: base p, height q
    float f = fract((p - d.p.y) / q + t * 0.11);
    d.p.y = p - f * q;
    // Drawn as straight columns; the curl belongs to the height a dot has reached.
    d.p.x += sin(f * 8.5 - t * 1.4 + d.p.x * 0.013) * q * 0.055 * (0.25 + f) + (seed - 0.5) * q * 0.09 * f;
    d.a *= smoothstep(0.0, 0.14, f) * (1.0 - f);
    d.s *= 1.0 + f * 0.7;
  } else if (kind == 3) { // water lying flat
    d.p.x += sin(t * 0.9 + d.p.y * 0.21) * 3.0;
    d.p.y += sin(d.p.x * 0.06 - t * 2.4) * 1.1;
    d.a *= 0.68 + 0.32 * sin(d.p.x * 0.045 + t * 2.0 + d.p.y * 0.13);
  } else if (kind == 4) { // spray and dust
    d.p += vec2(sin(t * 1.1 + seed * 40.0), cos(t * 0.9 + seed * 23.0)) * (2.0 + 6.0 * seed);
    d.a *= 0.65 + 0.35 * sin(t * 1.7 + seed * 30.0);
  } else if (kind == 5) { // light going out from p, q
    vec2 away = d.p - vec2(p, q);
    float turn = sin(t * 0.12) * 0.09;
    away = mat2(cos(turn), sin(turn), -sin(turn), cos(turn)) * away;
    d.p = vec2(p, q) + away;
    d.a *= 0.55 + 0.45 * sin(length(away) * 0.11 - t * 2.6);
  } else if (kind == 6) { // drifting cloud: left p, width q
    float f = fract((d.p.x - p) / q + t * 0.022);
    d.p.x = p + f * q;
    d.p.y += sin(f * 12.0 + t * 0.6) * 2.0;
    d.a *= smoothstep(0.0, 0.15, f) * (1.0 - smoothstep(0.85, 1.0, f));
  } else if (kind == 7) { // a pin, bobbing
    d.p.y -= (0.5 + 0.5 * sin(t * 2.2 + p)) * 4.0;
  } else if (kind == 8) { // a pulse travelling along roads, out from p, q
    float wave = pow(0.5 + 0.5 * sin(distance(d.p, vec2(p, q)) * 0.035 - t * 2.1), 10.0);
    d.s *= 1.0 + wave * 0.65;
    d.a = min(1.0, d.a + wave * 0.35);
  } else if (kind == 9) { // a ring spreading from p, q
    float f = fract(t * 0.55);
    d.p = vec2(p, q) + (d.p - vec2(p, q)) * (0.5 + 2.1 * f);
    d.a *= 1.0 - f;
  } else if (kind == 10) { // the feed scrolling past: top p, loop length q
    float rel = mod(d.p.y - p - t * 34.0, q);
    float gone = clamp(1.0 - rel / (u_stage.w * 0.26), 0.0, 1.0);
    d.p.y = p + rel - gone * gone * 70.0 * seed;
    d.p.x += (seed - 0.5) * 150.0 * gone * gone;
    d.a *= (1.0 - gone) * clamp((u_stage.w - rel) / 70.0, 0.0, 1.0);
  } else if (kind == 11) { // a bird: body at p, its own beat q
    d.p.y += abs(d.p.x - p) * sin(t * 4.5 + q) * 0.55 + sin(t * 0.7 + q) * 6.0;
    d.p.x += sin(t * 0.28 + q) * 26.0;
  } else if (kind == 12) { // a reel's progress bar: left p, width q
    d.a *= d.p.x < p + q * fract(t * 0.13) ? 1.0 : 0.18;
  } else if (kind == 14) { // the boomerang, drawn round p, q: wherever it has got to
    float c = cos(u_throw.w), s = sin(u_throw.w);
    d.p = u_throw.xy + mat2(c, s, -s, c) * (d.p - vec2(p, q)) * u_throw.z;
    d.p += vec2(sin(t * 0.8 + seed * 6.28), cos(t * 0.65 + seed * 17.0)) * 0.6;
  } else if (kind == 15) { // the carried reel: p, q from its centre
    d.p = u_held.xy + vec2(p, q) * u_held.z;
    d.s *= clamp(u_held.z * 1.3, 0.55, 1.0);
    d.a *= u_show.z;
  } else if (kind == 16) { // a wall of reels: row p, cell q
    float wide = u_wall.y / u_wall.z;
    float centre = u_wall.x + (mod(q, u_wall.z) + 0.5) * wide;
    float way = mod(p, 2.0) < 0.5 ? 1.0 : -1.0;
    float now = u_wall.x + mod(centre - u_wall.x + way * u_show.x * wide, u_wall.y);
    d.p.x += now - centre;
    float luck = fract(sin(q * 12.9898 + floor(t * 6.0) * 78.233) * 43758.5453);
    if (luck < u_show.y) {
      d.c = u_colors[luck < u_show.y * 0.4 ? 2 : 5];
      d.a = 1.0;
      d.s *= 1.6;
    }
    d.a *= smoothstep(0.0, wide * 0.45, min(now - u_wall.x, u_wall.x + u_wall.y - now)) * (1.0 - 0.75 * u_show.w);
    if (abs(q - u_wall.w) < 0.5) d.a *= 1.0 - u_show.z;
  } else if (kind == 17) { // a string light, coming on at its own time p
    float on = smoothstep(-0.3, 0.6, sin(t * 2.4 + p));
    d.a *= 0.25 + 0.75 * on;
    d.s *= 0.8 + 0.5 * on;
    d.p += vec2(sin(t * 0.8 + seed * 6.28), cos(t * 0.65 + seed * 17.0)) * 0.5;
  } else if (kind == 13) { // the pile: order p
    float here = clamp((u_pile - p) / 1.6, 0.0, 1.0);
    float left = pow(1.0 - here, 3.0);
    d.p.y -= left * (u_view.y * 0.45 + 200.0 * seed);
    d.p.x += left * (seed - 0.5) * 130.0;
    d.a *= here;
    d.p += vec2(sin(t * 0.8 + seed * 6.28), cos(t * 0.65 + seed * 17.0)) * 0.6;
  } else { // at rest, but breathing
    d.p += vec2(sin(t * 0.8 + seed * 6.28), cos(t * 0.65 + seed * 17.0)) * 0.7;
  }
  return d;
}

void main() {
  float seed = float((uint(gl_VertexID) * 2654435761u) >> 8) / 16777216.0;
  Dot d;
  if (u_mix <= 0.0) d = state(u_from, seed);
  else if (u_mix >= 1.0) d = state(u_to, seed);
  else if (u_snap > 0.5) { // a phone: move together and thin out on the way, so two pictures never overlap
    Dot a = state(u_from, seed), b = state(u_to, seed);
    float k = smoothstep(0.0, 1.0, clamp(u_mix * 1.15 - seed * 0.15, 0.0, 1.0));
    d = Dot(mix(a.p, b.p, k), mix(a.c, b.c, step(0.5, k)), mix(a.a, b.a, k) * (1.0 - 0.9 * sin(3.14159265 * k)), mix(a.s, b.s, k));
  } else {
    Dot a = state(u_from, seed), b = state(u_to, seed);
    // Dots leave a few at a time, the ones bound for the top first, like pouring.
    float delay = seed * 0.55 + 0.28 * clamp((b.p.y - u_stage.y) / u_stage.w, 0.0, 1.0);
    float k = clamp(u_mix * 1.8 - delay * 0.95, 0.0, 1.0);
    k = k * k * k * (k * (k * 6.0 - 15.0) + 10.0);
    float loose = sin(3.14159265 * k);
    vec2 swirl = vec2(sin(a.p.y * 0.017 + seed * 2.0) + (seed - 0.5),
                      cos(a.p.x * 0.015 + seed * 2.0) + (fract(seed * 7.0) - 0.5));
    d = Dot(mix(a.p, b.p, k) + swirl * loose * 30.0, mix(a.c, b.c, k),
            mix(a.a, b.a, k), mix(a.s, b.s, k));
  }
  vec2 off = d.p - u_pointer.xy;
  float far = length(off);
  float push = max(0.0, 1.0 - far / 95.0);
  d.p += off / max(far, 0.001) * push * push * 44.0 * u_pointer.z;

  v_color = d.c;
  v_alpha = d.a;
  v_size = d.s * u_dpr;
  gl_PointSize = v_size + 1.5;
  gl_Position = vec4(d.p.x / u_view.x * 2.0 - 1.0, 1.0 - d.p.y / u_view.y * 2.0, 0.0, 1.0);
  if (v_alpha < 0.02) gl_Position.x = 3.0; // not worth painting
}`;

  const FRAGMENT = `#version 300 es
precision mediump float;
in vec3 v_color;
in float v_alpha, v_size;
out vec4 color;
void main() {
  float from = length(gl_PointCoord - 0.5) * (v_size + 1.5);
  float a = clamp(v_size * 0.5 - from + 0.5, 0.0, 1.0) * v_alpha;
  color = vec4(v_color * a, a);
}`;

  function shader(gl, type, source) {
    const s = gl.createShader(type);
    gl.shaderSource(s, source);
    gl.compileShader(s);
    if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s));
    return s;
  }

  /** Returns null when the browser cannot do this; the page reads without it. */
  function create(canvas, count, slots) {
    const gl = canvas.getContext('webgl2', { alpha: true, antialias: false, depth: false, stencil: false, premultipliedAlpha: true });
    if (!gl) return null;
    let program, uniforms, textures;
    try {
      program = gl.createProgram();
      gl.attachShader(program, shader(gl, gl.VERTEX_SHADER, VERTEX));
      gl.attachShader(program, shader(gl, gl.FRAGMENT_SHADER, FRAGMENT));
      gl.linkProgram(program);
      if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program));
    } catch (error) {
      console.warn('The dot field could not start:', error.message);
      return null;
    }
    gl.useProgram(program);
    uniforms = Object.fromEntries(['a', 'b', 'count', 'from', 'to', 'mix', 'time', 'dpr', 'pile', 'view', 'stage', 'pointer', 'colors', 'throw', 'held', 'wall', 'show', 'snap']
      .map((name) => [name, gl.getUniformLocation(program, `u_${name}`)]));
    const rows = count / WIDE;
    textures = [0, 1].map((unit) => {
      const t = gl.createTexture();
      gl.activeTexture(gl.TEXTURE0 + unit);
      gl.bindTexture(gl.TEXTURE_2D, t);
      gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA32F, WIDE, rows * slots);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
      gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
      return t;
    });
    gl.uniform1i(uniforms.a, 0);
    gl.uniform1i(uniforms.b, 1);
    gl.uniform1i(uniforms.count, count);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);

    return {
      free() { textures.forEach((t) => gl.deleteTexture(t)); gl.deleteProgram(program); },
      colors(list) { gl.uniform3fv(uniforms.colors, list.flat()); },
      set(slot, { a, b }) {
        [a, b].forEach((data, unit) => {
          gl.activeTexture(gl.TEXTURE0 + unit);
          gl.bindTexture(gl.TEXTURE_2D, textures[unit]);
          gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, slot * rows, WIDE, rows, gl.RGBA, gl.FLOAT, data);
        });
      },
      resize(width, height, dpr) {
        canvas.width = Math.round(width * dpr);
        canvas.height = Math.round(height * dpr);
        gl.viewport(0, 0, canvas.width, canvas.height);
        gl.uniform2f(uniforms.view, width, height);
        gl.uniform1f(uniforms.dpr, dpr);
      },
      draw({ from, to, mix, time, pile, stage, pointer, fetch, snap }) {
        gl.uniform1f(uniforms.snap, snap ? 1 : 0);
        gl.uniform1i(uniforms.from, from);
        gl.uniform1i(uniforms.to, to);
        gl.uniform1f(uniforms.mix, mix);
        gl.uniform1f(uniforms.time, time);
        gl.uniform1f(uniforms.pile, pile);
        gl.uniform4f(uniforms.stage, stage.x, stage.y, stage.w, stage.h);
        gl.uniform3f(uniforms.pointer, pointer.x, pointer.y, pointer.strength);
        if (fetch) {
          gl.uniform4fv(uniforms.throw, fetch.boom);
          gl.uniform3fv(uniforms.held, fetch.held);
          gl.uniform4fv(uniforms.wall, fetch.wall);
          gl.uniform4fv(uniforms.show, fetch.show);
        }
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.drawArrays(gl.POINTS, 0, count);
      },
    };
  }

  // No graphics card (software drawing), or a small phone: draw less, and without one hold still.
  let kind;
  function device() {
    if (kind) return kind;
    const gl = document.createElement('canvas').getContext('webgl2', { failIfMajorPerformanceCaveat: true });
    const info = gl?.getExtension('WEBGL_debug_renderer_info');
    const soft = !gl || /swiftshader|llvmpipe|softpipe|software/i.test(gl.getParameter(info ? info.UNMASKED_RENDERER_WEBGL : gl.RENDERER));
    gl?.getExtension('WEBGL_lose_context')?.loseContext();
    kind = { soft, small: soft || (navigator.hardwareConcurrency || 8) <= 4 || (navigator.deviceMemory || 8) <= 4 };
    return kind;
  }

  return { create, device };
})();
