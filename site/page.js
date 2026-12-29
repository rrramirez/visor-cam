{
  // page
  const $ = (s) => document.querySelector(s),
    $$ = (s) => [...document.querySelectorAll(s)];
  const cl = (x, a = 0, b = 1) => Math.min(b, Math.max(a, x)),
    k = (u, a, b) => {
      const x = cl((u - a) / (b - a));
      return x * x * (3 - 2 * x);
    },
    mix = (a, b, t) => a + (b - a) * t;
  const still = matchMedia("(prefers-reduced-motion: reduce)").matches;
  const show = (e, o) => {
    e.style.opacity = o;
    e.style.visibility = o > 0.01 ? "visible" : "hidden";
  };
  const stage = $("#stage"),
    track = $("#track"),
    view = $("#view"),
    desk = $("#desk"),
    lock = $("#lock"),
    note = $("#note"),
    bub = $("#bubble"),
    cur = $("#cursor"),
    strip = $("#strip"),
    wave = $("#wave"),
    caps = $$(".cap"),
    shade = $("#shade"),
    flags = $$("#flags span"),
    src = $$("#src li"),
    hud = $("#hud"),
    align = $("#align"),
    lines = $("#lines"),
    said = $$("#lines li"),
    head = $("header"),
    doc = $(".doc"),
    side = $(".side"),
    call = $("#call"),
    T = (s, v) => {
      const e = $(s);
      if (e.textContent !== v) e.textContent = v;
    };
  // where each chapter starts, in screens scrolled
  const AT = [0, 2.1, 3.9, 5.3, 6.7, 8.3, 9.9, 11.6],
    END = 14.1,
    NAMES = ["Start", "Record", "Camera", "Blur", "Pauses", "Transcript", "Agents", "Private"],
    TR = AT[5],
    AG = AT[6],
    PR = AT[7];
  const btns = NAMES.map((n, i) => {
    const b = document.createElement("button");
    b.type = "button";
    b.textContent = n;
    b.append(document.createElement("i"));
    b.setAttribute("aria-label", "Go to " + n);
    b.style.flexGrow = (AT[i + 1] ?? END) - AT[i];
    b.onclick = () =>
      scrollTo({
        top: track.offsetTop + (i ? AT[i] + 0.8 : 0) * stage.clientHeight,
        behavior: still ? "auto" : "smooth",
      });
    $("#line").append(b);
    return b;
  });
  wave.innerHTML = "<i></i>".repeat(80);
  const wv = [...wave.children];
  const CL = [[150], [90, 1], [190], [70, 1], [130], [110, 1], [220]];
  const el = (tag, css = {}, ...kids) => {
    const e = document.createElement(tag);
    Object.assign(e.style, css);
    e.append(...kids);
    return e;
  };
  $("#clips").append(
    ...CL.map(([w, g]) => {
      const d = el(
        "div",
        {},
        ...(g
          ? []
          : Array.from({ length: (w / 6) | 0 }, (_, i) =>
              el("i", { height: 14 + 66 * Math.abs(Math.sin(i * 1.7 + w) * Math.cos(i * 0.6)) + "%" }),
            )),
      );
      if (g) d.className = "gap";
      return d;
    }),
  );
  const cs = [...$("#clips").children];
  const RECT = [
      [0, 0, 1000, 625],
      [46, 58, 618, 448],
      [46, 58, 908, 448],
      [80, 196, 556, 256],
      [0, 0, 1000, 625],
      [632, 32, 358, 98],
    ],
    lerpR = (a, b, t) => a.map((v, i) => mix(v, b[i], t)),
    PATH = [
      [820, 560],
      [330, 190],
      [600, 330],
      [830, 230],
    ];
  const scene = makeScene($("#gl"), FRAG);
  // heading tape: one mark every 5 degrees, a number every 15; the glass really does turn by what it says
  const PX = 6;
  for (let i = 0; i < 49; i++) {
    const d = i * 5 - 120,
      left = d * PX + "px",
      m = el("i", { left });
    if (d % 15 === 0) {
      m.className = "n";
      $("#deg").append(el("span", { left }, String((300 + d + 720) % 360)));
    }
    $("#deg").append(m);
  }
  // the two gauges follow the edge of the visor: power on the left, your voice on the right
  let gl_ = 0,
    gw = 0,
    gh = 0;
  const arc = (W, H, sx, a, b) => {
    const at = (t) => {
      const y = mix(0.76, 0.24, t);
      return [(sx > 0 ? 0 : W) + sx * W * (0.03 + 0.022 * Math.pow(Math.abs(y - 0.5) / 0.26, 2)), y * H];
    };
    let d = "";
    for (let i = 0; i <= 24; i++) {
      const p = at(mix(a, b, i / 24));
      d += (i ? "L" : "M") + p[0].toFixed(1) + " " + p[1].toFixed(1);
    }
    return d;
  };
  const beat = (x) => {
    x = ((x % 1) + 1) % 1;
    const g = (c, w) => Math.exp(-Math.pow((x - c) / w, 2));
    return (
      0.12 * g(0.18, 0.03) -
      0.14 * g(0.27, 0.01) +
      g(0.3, 0.012) -
      0.28 * g(0.335, 0.012) +
      0.22 * g(0.52, 0.045)
    );
  };
  let bpm = 62,
    phase = 0,
    clean = -9,
    chWas = 0,
    vel = 0,
    goalWas = 0;
  // intro clock, in seconds: bare eyes, helmet on (0.7 to 2.4), sealed, display starts (2.7 to 4.7), headline (4.8)
  // It plays once per visit, and not for someone who came for a section or is already down the page.
  const seen = () => {
    try {
      const s = sessionStorage.visorIntro;
      sessionStorage.visorIntro = "1";
      return !!s;
    } catch {
      return false;
    }
  };
  var boot = still || seen() || location.hash.length > 1 || scrollY > innerHeight * 0.5 ? 9 : 0;
  let u = 0,
    mx = 0,
    my = 0,
    tx = 0,
    ty = 0,
    last = 0,
    slow = 0,
    n = 0;
  document.body.classList.add("live");
  document.body.classList.toggle("booting", boot < 4.2);
  $("#again").onclick = () => {
    scrollTo({ top: 0, behavior: "instant" });
    u = 0;
    boot = 0;
  };
  addEventListener("pointermove", (e) => {
    if (e.pointerType === "mouse") {
      tx = (e.clientX / innerWidth) * 2 - 1;
      ty = 1 - (e.clientY / innerHeight) * 2;
    }
  });
  for (const v of ["keydown", "pointerdown"])
    addEventListener(v, (e) => {
      if (boot > 0.3 && boot < 4.8 && !e.metaKey && e.target.id !== "again") boot = 4.8;
    });

  function frame(now) {
    requestAnimationFrame(frame);
    const H = stage.clientHeight,
      W = innerWidth,
      goal = (scrollY - track.offsetTop) / H,
      dt = Math.min(now - last, 100);
    last = now;
    head.classList.toggle("solid", track.getBoundingClientRect().bottom < 90);
    if (!H || goal > END + 1.2) return;
    boot += (dt / 1000) * (goal > 0.12 && boot < 4.8 ? 5 : 1);
    const B = boot;
    document.body.classList.toggle("booting", B < 4.2);
    u = still || Math.abs(goal - u) > 4 ? goal : mix(u, goal, 1 - Math.exp(-dt / 100));
    if (!still) {
      mx = mix(mx, tx, 0.045);
      my = mix(my, ty, 0.045);
    }
    const t = still ? 6 : now / 1000,
      tall = W <= 820,
      off = k(u, END - 1.15, END - 0.15);
    const worn = cl((B - 0.7) / 1.7),
      on = worn * (1 - off),
      seal = B > 2.4 && B < 3 ? Math.exp(-(B - 2.4) * 9) * Math.sin((B - 2.4) * 46) : 0;
    const fog = still
        ? 0
        : k(B, 2.35, 2.6) * (1 - k(B, 2.9, 4.6)) * 0.9 +
          0.07 * Math.max(0, Math.sin(t * 1.3)) * k(B, 5, 6) * (1 - off),
      pow = k(B, 2.7, 3.1) * (1 - off),
      up = k(B, 2.75, 3.05) * (1 - k(u, END - 1.3, END - 1));
    stage.style.transform = seal ? `translateY(${seal * 7}px)` : "";
    vel = mix(vel, (Math.abs(goal - goalWas) / Math.max(dt, 8)) * 1000, 0.06);
    goalWas = goal;
    const ch = AT.findLastIndex((a) => u >= a - 0.05);
    if (ch !== chWas) {
      chWas = ch;
      clean = t;
    } // a pulse through the glass throws the water off
    const pw_ = tall ? Math.min(W - 52, (H * 0.8 - 340) / 0.7) : Math.min(W * 0.43, (H - 300) * 1.6),
      ii = k(u, 1.7, 2.4),
      X0 = (tall ? (W - pw_) / 2 : W * 0.848 - pw_) - mx * 14,
      Y0 = (tall ? Math.max(152, H * 0.185) : (H - pw_ * 0.625) / 2 - 4) + my * 9;
    const yaw = mx * 0.13,
      since = still ? 99 : t - clean;
    if (scene) {
      scene.draw({
        uM: [yaw, my * 0.02],
        uT: [t],
        uU: [u],
        uO: [still && off < 0.5 ? 1 : on],
        uF: [fog],
        uG: [pow],
        uX: [k(u, 1, PR), since, ii * (1 - k(u, PR - 0.2, PR + 0.3)), 0],
      });
      if (n++ > 20) {
        slow = mix(slow, dt, 0.05);
        if (slow > 24 && scene.q > 0.4) {
          scene.q *= 0.85;
          slow = 16;
        }
      }
    }
    // display start: the image for each eye drifts together until it is one, while the inputs report in
    const al = k(B, 2.8, 3.05) * (1 - k(B, 4.45, 4.8));
    align.style.opacity = al * 0.9;
    if (al > 0.01) {
      const d = (1 - k(B, 3.05, 4.2)) * 34 + (1 - k(B, 3.05, 3.6)) * Math.sin(B * 17) * 3;
      $("#e1").setAttribute("transform", `translate(${-d} ${d * 0.16})`);
      $("#e2").setAttribute("transform", `translate(${d} ${-d * 0.16})`);
      align.style.filter = `blur(${(1 - k(B, 3, 4)) * 2.5}px)`;
    }
    hud.style.opacity = up * (B < 3.4 ? 0.55 + 0.45 * Math.sign(Math.sin(B * 60)) : 1);
    hud.style.transform = `translate(${mx * -4}px,${my * 4}px)`;
    const cam = u > 4.05 && u < END - 1.5,
      rec = u > 2.2 && u < END - 1.5;
    src.forEach((e, j) => {
      const ok = B > 3.3 + j * 0.22,
        lv = j < 4 && (j ? cam : rec);
      e.className = ok ? (lv ? "on live" : "on") : "";
      const s = !ok ? "Checking" : j === 4 ? "None" : lv ? "Live" : "Ready",
        m = e.lastElementChild;
      if (m.textContent !== s) m.textContent = s;
    });
    // the suit: it wakes with the display, drains as you go, and your pulse follows how fast you scroll
    const wake = k(B, 2.8, 4.1),
      gone = cl(u / END);
    bpm = mix(bpm, 62 + Math.min(46, vel * 16) + (cam && u < 5.4 ? 5 : 0), 0.02);
    phase += (dt / 60000) * bpm;
    const power = wake * (97 - 13 * gone);
    T("#pw", String(Math.round(power)));
    T("#air", String(Math.round(k(B, 2.4, 3.7) * (99 - 6 * gone))));
    T("#bpm", B < 3.2 ? "--" : String(Math.round(bpm)));
    T("#tin", String(Math.round(mix(6, 21, k(B, 2.6, 5)))));
    if (n % 2 === 0) {
      let d = "";
      for (let i = 0; i <= 60; i++)
        d +=
          i * 1.5 + "," + (19 - 17 * beat(phase - ((60 - i) / 60) * 1.7) * k(B, 3.1, 3.5)).toFixed(1) + " ";
      $("#ecg").setAttribute("points", d);
    }
    if (!tall) {
      if (gw !== W || gh !== H) {
        gw = W;
        gh = H;
        $("#la").setAttribute("d", arc(W, H, 1, 0, 1));
        $("#ra").setAttribute("d", arc(W, H, -1, 0, 1));
        let d = "";
        for (let i = 0; i <= 10; i++)
          for (const s of [1, -1]) {
            const a = arc(W, H, s, i / 10, i / 10)
              .slice(1)
              .split("L")[0]
              .split(" ");
            d += `M${a[0]} ${a[1]}h${s * (i % 5 ? 5 : 10)}`;
          }
        $("#tk").setAttribute("d", d);
      }
      const voice =
        cam && !still
          ? 0.18 +
            0.62 *
              Math.abs(
                Math.sin(t * 3.1) * Math.sin(t * 1.7 + 1) * Math.sin(t * 7.3) * 0.6 + Math.sin(t * 2.2) * 0.4,
              )
          : cam
            ? 0.5
            : 0.015;
      gl_ = mix(gl_, voice, 0.2);
      $("#lf").setAttribute("d", arc(W, H, 1, 0, Math.max(0.002, power / 100)));
      $("#rf").setAttribute("d", arc(W, H, -1, 0, gl_));
    }
    $("#deg").style.transform = `translateX(${-yaw * 57.3 * PX * wake - (1 - wake) * 160}px)`;
    const CALL = [
      ,
      [u < 2.55 ? "Whole screen" : u < 2.9 ? "Window locked" : u < 3.25 ? "App locked" : "Area locked"],
      ["Camera and voice live"],
      [u < 5.95 ? "Sign-in code in view" : "Hidden"],
      [u < 7.35 ? "3 silences found" : "Silences removed"],
      [u < TR + 0.6 ? "4 lines heard" : u < TR + 1 ? "Line selected" : "Cut from the video"],
      ["Agent at the controls"],
      0,
    ][ch];
    const co = CALL
      ? k(u, AT[ch] + 0.35, AT[ch] + 0.5) * (1 - k(u, (AT[ch + 1] ?? END) - 0.3, (AT[ch + 1] ?? END) - 0.1))
      : 0;
    call.style.opacity = co;
    if (co > 0.01) {
      T("#call", CALL[0]);
      call.style.transform = `translate(${X0}px,${Y0 - (tall ? 26 : 34)}px)`;
    }
    caps.forEach((c, j) => {
      const a = AT[j],
        b = AT[j + 1] ?? END - 0.7,
        o = j
          ? k(u, a + 0.1, a + 0.4) * (1 - k(u, b - 0.3, b - 0.05))
          : k(B, 4.7, 5.5) * (1 - k(u, 0.25, 0.8));
      show(c, o);
      c.style.pointerEvents = o > 0.5 ? "auto" : "none";
    });
    show(shade, k(B, 4.3, 5.2) * (1 - k(u, PR - 0.2, PR + 0.2) * 0.6) * (1 - k(u, END - 1.3, END - 0.7)));
    btns.forEach((b, j) => {
      const a = AT[j],
        e = AT[j + 1] ?? END;
      b.classList.toggle("on", j === ch);
      b.style.setProperty("--p", cl((u - a) / (e - a)));
    });
    const sec = Math.floor(cl(u / END) * 60);
    $("#tc span").textContent = `${(sec / 60) | 0}:${String(sec % 60).padStart(2, "0")}`;
    const vis = k(u, 1.75, 2.25) * (1 - k(u, PR - 0.2, PR + 0.15));
    show(view, vis);
    if (vis > 0.01) {
      const s = pw_ / 1000,
        cut = k(u, 6.75, 7.05);
      view.style.transform = `translate(${X0}px,${Y0}px) scale(${s}) perspective(1500px) rotateY(${tall || still ? 0 : -7 - mx * 2}deg) rotateX(${still ? 0 : my * -1.5}deg)`;
      desk.style.transform = `scale(${mix(1, 0.8, cut)})`;
      const m = (u - 2.45) / 0.32,
        mi = cl(Math.floor(m), 0, 3),
        r = m < 0 ? RECT[0] : lerpR(RECT[mi], RECT[Math.min(mi + 1, 3)], k(m - mi, 0.55, 1));
      let R = lerpR(r, RECT[4], k(u, 3.8, 4.05));
      R = lerpR(R, RECT[5], k(u, 5.65, 5.95));
      lock.style.cssText = `left:${R[0]}px;top:${R[1]}px;width:${R[2]}px;height:${R[3]}px;opacity:${1 - cut}`;
      // what isn't being recorded falls back
      const D = k(u, 2.55, 2.8) * (1 - k(u, 3.8, 4.05)),
        x1 = R[0] + 6,
        y1 = R[1] + 6,
        x2 = x1 + R[2],
        y2 = y1 + R[3];
      const mk =
        D > 0.01
          ? `linear-gradient(#000,#000) ${x1 - 6}px ${y1 - 6}px/${x2 - x1}px ${y2 - y1}px no-repeat,linear-gradient(rgba(0,0,0,${1 - 0.74 * D}),rgba(0,0,0,${1 - 0.74 * D}))`
          : "none";
      desk.style.webkitMask = mk;
      desk.style.mask = mk;
      // the transcript takes the windows' place; the line that's cut takes its clip with it
      const tr = k(u, TR + 0.05, TR + 0.35) * (1 - k(u, AG - 0.25, AG - 0.02)),
        pick = k(u, TR + 0.6, TR + 0.7),
        gone_ = k(u, TR + 1, TR + 1.25);
      show(lines, tr);
      lines.classList.toggle("tall", tall);
      said[2].style.setProperty("--pick", pick);
      said[2].style.opacity = 1 - gone_;
      said[2].style.marginBottom = -gone_ * (tall ? 104 : 92) + "px";
      doc.style.opacity = side.style.opacity = 1 - tr;
      bub.style.visibility = tr > 0.99 ? "hidden" : "visible";
      doc.style.transform = `translate(${mx * -5}px,${my * 4}px)`;
      side.style.transform = `translate(${mx * -13}px,${my * 9}px)`;
      const b1 = k(u, 4.05, 4.35),
        b2 = k(u, 4.65, 5);
      bub.style.transform = `translate(${mix(30, 785, b2)}px,${mix(415, 412, b2)}px) scale(${mix(0.8, 1, b1)})`;
      bub.style.opacity = b1 * (1 - tr);
      const wo = k(u, 4.15, 4.45) * (1 - k(u, 5.1, 5.35));
      show(wave, wo);
      if (wo > 0.01)
        wv.forEach(
          (c, j) =>
            (c.style.transform = `scaleY(${0.04 + 0.9 * Math.abs(Math.sin(j * 0.43 + t * 3.1) * Math.sin(j * 0.17 - t * 1.7) * Math.sin(j * 0.09 + t * 0.9))})`),
        );
      note.style.transform = `translateX(${mix(390, 0, k(u, 5.35, 5.6))}px)`;
      note.style.opacity = k(u, 5.35, 5.6) * (1 - tr);
      note.style.filter = `blur(${k(u, 5.95, 6.25) * 12}px)`;
      show(strip, cut);
      strip.style.transform = `translateY(${mix(700, 555, cut)}px)`;
      const c = k(u, 7.3, 7.8);
      cs.forEach((d, j) => {
        const g = CL[j][1],
          a = g ? c : j === 4 ? gone_ : 0;
        d.style.width = CL[j][0] * (1 - a) + "px";
        d.style.opacity = 1 - a;
        d.style.marginRight = 4 * (1 - a) + "px";
        d.style.padding = g ? "0" : `0 ${6 * (1 - a)}px`;
        if (j === 4) d.classList.toggle("gap", pick > 0.5);
      });
      const ag = k(u, AG + 0.05, AG + 0.3);
      show(cur, ag);
      const pp = cl((u - AG - 0.25) / 1.05) * 3,
        pi = Math.min(pp | 0, 2),
        pt = k(pp - pi, 0, 0.75);
      cur.style.transform = `translate(${mix(PATH[pi][0], PATH[pi + 1][0], pt)}px,${mix(PATH[pi][1], PATH[pi + 1][1], pt)}px)`;
      flags.forEach((f, j) => {
        const a = k(pp, j + 0.7, j + 0.95);
        show(f, a);
        f.style.left = [216, 372, 568][j] + "px";
        f.style.transform = `translateY(${(1 - a) * -16}px)`;
      });
    }
  }
  requestAnimationFrame(frame);
}
