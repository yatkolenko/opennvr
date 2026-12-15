(i) => {
  // The four views share the same landscape. Seeded foliage and lighting
  // keep every capture independent of the host and the time of day.
  const c = document.createElement('canvas'), w = c.width = 1200, h = c.height = 676;
  const ctx = c.getContext('2d');
  const sky = ctx.createLinearGradient(0, 0, 180, h);
  const palette = [
    ['#264782', '#6fb8ca', '#f0b879', '#123c44', '#09292f', '#193744', '#142930', '#ffcd81'],
    ['#4f5c80', '#e5ac8b', '#ffc581', '#484f4b', '#223638', '#35565c', '#132933', '#ffcd83'],
    ['#1e2d50', '#606993', '#e4927f', '#27394c', '#122331', '#365166', '#142938', '#ffdb95'],
    ['#526b81', '#a6c4cd', '#ffead6', '#477572', '#174745', '#233b40', '#122b2b', '#ffe39b']
  ][i];
  let seed = 98431 + 821 * i;
  const rnd = () => ((seed = seed * 16807 % 2147483647) / 2147483647);
  function poly(fill, ...points) {
    ctx.beginPath();
    for (let j = 0; j < points.length; j += 2) ctx.lineTo(points[j], points[j + 1]);
    ctx.closePath();
    ctx.fillStyle = fill;
    ctx.fill();
  }
  function box(x, y, a, b, color) {
    ctx.fillStyle = color;
    ctx.fillRect(x, y, a, b);
  }
  function circle(x, y, r, color) {
    ctx.beginPath();
    ctx.arc(x, y, r, 0, Math.PI * 2);
    ctx.fillStyle = color;
    ctx.fill();
  }
  function lamp(x, y, r, color) {
    const g = ctx.createRadialGradient(x, y, 0, x, y, r);
    g.addColorStop(0, color + 'a0');
    g.addColorStop(1, color + '00');
    circle(x, y, r, g);
  }
  function pine(x, y, height, color) {
    let l = height * 0.2;
    box(x - 2, y - height, 4, height, color);
    for (let a = 0; a < 14; a++) {
      let b = l * (a + 2) / 12 * (0.6 + rnd() * 0.4), v = y - height + a * height / 17;
      poly(
          color, x, v, x + b, v + height / 5, x + b / 2, v + height / 6, x, v + height / 4,
          x - b * 0.5, v + height / 6, x - b, v + height / 5);
    }
  }
  function bush(x, y, r, color) {
    for (let a = 0; a < 36; a++) {
      let t = rnd() * Math.PI * 2, b = rnd() * r;
      circle(x + Math.cos(t) * b, y + Math.sin(t) * b * .72, r * (.27 + rnd() * .23), color);
    }
  }
  function tree(x, y, height, color) {
    box(x - height * .035, y - height * .8, height * .07, height * .8, color);
    for (let a = 0; a < 36; a++) {
      const t = rnd() * Math.PI * 2, b = rnd() * height * .25;
      bush(
          x + Math.cos(t) * b, y - height * .68 + Math.sin(t) * b * .9,
          height * (.12 + rnd() * .06), color);
    }
  }
  sky.addColorStop(0, palette[0]);
  sky.addColorStop(.4, palette[1]);
  sky.addColorStop(.65, palette[2]);
  box(0, 0, w, h, sky);
  const moon = 290 + 125 * i;
  lamp(moon, 161, 205, palette[7]);
  circle(moon, 161, 47, '#ffe5a8');
  for (let j = 0; j < 42; j++) {
    const x = rnd() * w, y = rnd() * 265, r = rnd() * 80;
    poly('#ffdbbc17', x - r, y, x + r, y - 7, x + r * 1.7, y + 6, x - r * 1.4, y + 11);
  }
  for (let j = 0; j < 65; j++) pine(rnd() * w, 398, 50 + rnd() * 188, palette[3]);
  box(0, 395, w, h, palette[3]);
  for (let j = 0; j < 48; j++) bush(rnd() * w, 410, 20 + rnd() * 80, palette[4]);
  for (let j = 0; j < 72; j++) box(j * 17, 340, 15, 93, '#314753');
  box(0, 345, w, 7, palette[5]);
  box(0, 420, w, 9, palette[5]);
  for (let j = 0; j < 9; j++) box(j * 150, 334, 14, 100, palette[6]);
  const center = [735, 560, 435, 510][i];
  poly(palette[5], center - 32, 402, center + 22, 402, center + 265, 676, center - 420, 676);
  for (let j = 1; j < 10; j++) {
    let dy = j * j * 3;
    poly(
        '#182f3a5e', center - 30 - dy * 1.4, 402 + dy, center + 22 + dy * .9, 402 + dy,
        center + 22 + dy * .9, 404 + dy, center - 30 - dy * 1.4, 404 + dy);
  }
  function house(x, y, scale) {
    ctx.save();
    ctx.translate(x, y);
    ctx.scale(scale, scale);
    box(-365, -188, 752, 188, palette[6]);
    box(-365, -176, 520, 176, '#314557');
    for (let j = 0; j < 15; j++) box(-365, -174 + 12 * j, 520, 2, '#293948');
    box(-140, -276, 320, 135, '#273b48');
    box(-157, -279, 356, 12, '#102637');
    box(-140, -265, 320, 4, palette[4]);
    for (let j = 0; j < 5; j++)
      box(-108 + j * 52, -248, 49, 60, j === 1 || j === 2 ? '#ffce87' : '#56818c');
    box(-390, -187, 805, 21, '#122730');
    box(-390, -191, 805, 4, '#627988');
    box(-383, -164, 420, 4, '#617279');
    box(-54, -146, 108, 146, '#102739');
    box(-35, -134, 70, 134, '#77452f');
    for (let j = 0; j < 9; j++) box(-35, -134 + j * 15, 70, 3, '#562e24');
    box(19, -78, 4, 36, '#e1bf80');
    for (let j = 0; j < 4; j++) box(-303 + j * 56, -125, 52, 98, j === 2 ? '#ec9a52' : palette[7]);
    for (let j = 0; j < 4; j++) box(100 + j * 62, -122, 56, 94, j === 0 ? '#ab805b' : '#375665');
    for (const x of [-331, -66, 66, 375]) {
      lamp(x, -86, 82, palette[7]);
      box(x - 4, -105, 8, 21, '#fff4c7');
      poly('#ffdf9a29', x - 4, -84, x + 4, -84, x + 40, 0, x - 40, 0);
    }
    poly('#ffce8919', -65, 0, 64, 0, 122, 100, -129, 100);
    for (let j = 0; j < 9; j++) bush(-350 + j * 28, -10, rnd() * 12 + 20, palette[4]);
    for (let j = 0; j < 8; j++) bush(160 + j * 31, -10, rnd() * 24 + 18, palette[4]);
    ctx.restore();
  }
  if (i === 0 || i === 2) house(center, 440, i === 0 ? 1.06 : .84);
  if (i === 1) {
    house(140, 391, .62);
    box(center - 154, 275, 326, 160, palette[6]);
    for (let j = 0; j < 20; j++) box(center - 150 + 16 * j, 280, 14, 150, '#446064');
    box(center - 168, 265, 14, 174, palette[6]);
    box(center + 168, 265, 14, 174, palette[6]);
    for (const x of [center - 160, center + 175]) {
      circle(x, 261, 8, '#fff2ba');
      lamp(x, 262, 93, palette[7]);
    }
  }
  if (i === 3) {
    house(932, 403, .55);
    for (let j = 0; j < 9; j++) pine(210 + rnd() * 370, 452, 186 + rnd() * 242, palette[4]);
  }
  for (const j of [1, 2, 3, 4]) {
    let x = center - 89 - j * 66, y = 424 + j * 54;
    box(x - 3, y - 65, 8, 68, '#09232a');
    box(x - 6, y - 75, 14, 14, '#ffe894');
    lamp(x, y - 68, 65, palette[7]);
    x = center + 100 + j * 40;
    box(x - 3, y - 65, 8, 68, '#09232a');
    box(x - 6, y - 75, 14, 14, '#ffe894');
    lamp(x, y - 68, 65, palette[7]);
  }
  tree(67, 548, 569, palette[4]);
  tree(1136, 563, 536, palette[4]);
  for (let j = 0; j < 76; j++) {
    const q = rnd(), x = j % 2 ? 1100 + q * 140 : q * 150;
    bush(x, 460 + rnd() * 224, rnd() * 89 + 18, j % 3 ? palette[4] : palette[3]);
  }
  for (let j = 0; j < 78; j++) {
    const x = rnd() * w, y = rnd() * h;
    if (x > 360 && x < 960 || y < 400) continue;
    circle(x, y, 1 + rnd() * 2, '#ffd88a');
  }
  const vignette = ctx.createRadialGradient(620, 328, 267, 620, 328, 735);
  vignette.addColorStop(0, '#00000000');
  vignette.addColorStop(1, '#040f1966');
  box(0, 0, w, h, vignette);
  const frame = ctx.getImageData(0, 0, w, h);
  for (let n = 0; n < frame.data.length; n += 4) {
    const noise = (rnd() - .5) * 8;
    for (let j = 0; j < 3; j++) frame.data[n + j] += noise;
  }
  ctx.putImageData(frame, 0, 0);
  document.body.style = 'margin:0';
  document.body.replaceChildren(c);
}
