/**
 * Cabinet: one host holding five workspaces. A rounded filing cabinet stands
 * on a plinth; each drawer is a workspace, numbered with dots beside its pull.
 * The drawer under the pointer slides out and its neighbours shift a little,
 * staggered outwards from it, so one host serves many projects while only the
 * one addressed is open. At rest the middle drawer is half out and bright.
 * The slider is how far a drawer opens, in world units.
 */
const {
  Cam, clamp, facing, fit, poly, prism, proj, rings, rrect,
  tdone, tset, tval, tween, disposer, mk, place, pointer, put, reflect, register, solid,
} = HL;

const N = 5, W = 96, D = 60, DH = 22, GAP = 2.4, KICK = 5, HT = KICK + N * DH + 4, FACE = 1.6, STEP = 45;

/** Drawer i (0 at the top): its bottom and top heights. */
const zs = (i) => { const zb = HT - 4 - (i + 1) * DH + GAP / 2; return [zb, zb + DH - GAP]; };

/** The rest pose for an opening of o: the middle drawer half out, the others not quite flush. */
const restOut = (o) => [2.2, 0, o * 0.55, 0, 1.2];

function mount({ stage, svg, read }, value) {
  const bag = disposer();
  let OPEN = value;

  // Fitted to the cabinet with the lowest drawer at the slider's farthest reach.
  const C = Cam(45, 0.5, 1.46);
  fit(C, [[-7, -7, -5], [W + 7, -7, -5], [-7, D + 46, -5], [W + 7, D + 46, 0], [0, 0, HT], [W, D, HT]], 200, 158);
  const P = proj(C), front = facing(C);

  const g = mk("g", {}, svg);
  const [pr, pi] = rings(-7, -7, W + 7, D + 7, 9, 2.2);
  reflect(svg, g, P, front, pr, -5, 14);
  put(solid(g), prism(P, front, pr, pi, -5, 0));
  const [br, bi] = rings(0, 0, W, D, 5, 1.8);
  put(solid(g), prism(P, front, br, bi, 0, HT));

  // Drawers from the bottom up: a drawer that is out covers the faces below it.
  const drawers = [];
  for (let i = N - 1; i >= 0; i--) {
    const el = solid(g);
    const pull = mk("path", { class: "nf" }, el.g);
    const dots = [];
    for (let k = 0; k <= i; k++) dots.push(mk("circle", { r: 1.1, class: "dot off" }, el.g));
    drawers[i] = { i, el, pull, dots, tw: tween(restOut(OPEN)[i]), drawn: NaN };
  }

  function draw(d, out) {
    if (out === d.drawn) return;
    d.drawn = out;
    const [zb, zt] = zs(d.i), yf = D + FACE + out;
    const [ring, inner] = rings(5, D - 0.4, W - 5, yf, 3, 0.7);
    put(d.el, prism(P, front, ring, inner, zb, zt));
    const zc = (zb + zt) / 2, onFront = (q) => P(q.u, yf, q.v);
    d.pull.setAttribute("d", poly(rrect(30, zc - 2.2, 56, zc + 2.2, 2.2, 5).map(onFront)));
    d.dots.forEach((el, k) => place(el, P(W - 20 + k * 3.4, yf, zc)));
  }

  // Hit test on the plane of the drawer fronts at rest, which never moves.
  const p0 = P(0, D + FACE, 0), px = P(1, D + FACE, 0), pz = P(0, D + FACE, 1);
  const ex = [px[0] - p0[0], px[1] - p0[1]], ez = [pz[0] - p0[0], pz[1] - p0[1]], det = ex[0] * ez[1] - ex[1] * ez[0];
  function hit([sx, sy]) {
    const qx = sx - p0[0], qy = sy - p0[1];
    const x = (qx * ez[1] - qy * ez[0]) / det, z = (ex[0] * qy - ex[1] * qx) / det;
    if (x < -6 || x > W + 6 || z < KICK || z > HT - 4) return -1;
    return clamp(Math.floor((HT - 4 - z) / DH), 0, N - 1);
  }

  const B = register(stage, (_dt, now) => {
    let moving = false;
    for (const d of drawers) { draw(d, tval(d.tw, now)); if (!tdone(d.tw, now)) moving = true; }
    return moving;
  });
  bag.add(B.unregister);

  const REST_MARK = 2;
  let act = -2;
  /** Opens drawer a (-1 closes to the rest pose); the stagger spreads from the drawer opened, or the one let go. */
  function setActive(a, force) {
    if (a === act && !force) return;
    const now = performance.now(), from = a >= 0 ? a : act >= 0 ? act : REST_MARK, rest = restOut(OPEN);
    act = a;
    const lit = a >= 0 ? a : REST_MARK;
    for (const d of drawers) {
      const dist = Math.abs(d.i - from);
      const to = a < 0 ? rest[d.i] : d.i === a ? OPEN : Math.abs(d.i - a) === 1 ? 3.6 : 0;
      tset(d.tw, to, now, dist * STEP);
      d.el.sil.classList.toggle("hi", d.i === lit);
      d.pull.classList.toggle("hi", d.i === lit);
      d.dots.forEach((el) => { el.setAttribute("class", d.i === lit ? "dot" : "dot off"); });
    }
    read.textContent = a < 0 ? "rest" : "ws " + String(a + 1).padStart(2, "0");
    B.wake();
  }
  setActive(-1);

  bag.add(pointer(stage, { move: (p) => setActive(hit(p)), leave: () => setActive(-1) }));
  bag.add(() => svg.replaceChildren());

  return {
    set: (v) => { OPEN = v; setActive(act, true); },
    destroy: bag.dispose,
  };
}

hairline({
  name: "cabinet",
  means: "One host, many workspaces: the drawer under the pointer slides out, and its neighbours shift in turn.",
  rules: [1, 2, 5, 9],
  range: [18, 30, 42],
  tour: [[188, 104], [188, 188], [188, 132], null],
  mount,
});
