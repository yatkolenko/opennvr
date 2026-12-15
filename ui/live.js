const resource = (cam, kind) => 'cameras/' + encodeURIComponent(cam.id) + '/' + kind;

function waitFor(target, event, signal) {
  return new Promise((resolve, reject) => {
    function clear() {
      signal.removeEventListener('abort', failed);
      target.removeEventListener('error', failed);
      target.removeEventListener(event, complete);
    }
    function failed() { clear(); reject(new Error('Media interrupted')); }
    function complete() { clear(); resolve(); }
    target.addEventListener(event, complete);
    target.addEventListener('error', failed);
    signal.addEventListener('abort', failed);
    if (signal.aborted) failed();
  });
}

// Read one chunk only after the previous chunk has reached the media buffer.
// Avoid unbounded queues if a device cannot keep up with the live stream.
async function playStream(video, camera, signal, message, refresh, fallback) {
  const MS = window.MediaSource || window.ManagedMediaSource;
  if (!MS) return fallback(signal);
  const media = new MS();
  const url = URL.createObjectURL(media);
  const controller = new AbortController();
  const cancel = () => controller.abort();
  let deadline, decoderFailure = false;
  function kick() {
    clearTimeout(deadline);
    deadline = setTimeout(cancel, 16000);
  }
  video.disableRemotePlayback = true;
  signal.addEventListener('abort', cancel);
  video.addEventListener('error', cancel);
  const mediaSignal = controller.signal;
  kick();
  try {
    const ready = waitFor(media, 'sourceopen', mediaSignal);
    video.src = url;
    await ready;
    const res = await fetch('./api/' + resource(camera,'live'), {
      cache:'no-store', redirect:'error', signal:mediaSignal,
    });
    if (res.status === 401) refresh();
    if (!res.ok) throw new Error('Stream unavailable');
    const mime = 'video/mp4; codecs="' + res.headers.get('X-Codec') + '"';
    // Keep the advertised codec string intact, including hvc1 profile/tier.
    if (!MS.isTypeSupported(mime)) return fallback(signal);
    const source = media.addSourceBuffer(mime);
    source.addEventListener('error', () => { decoderFailure = true; }, {once:true});
    const reader = res.body.getReader();
    let started = false;
    while (!mediaSignal.aborted) {
      const {value, done} = await reader.read();
      if (done) break;
      source.appendBuffer(value);
      await waitFor(source, 'updateend', mediaSignal);
      if (!source.buffered.length) continue;
      const i = source.buffered.length - 1;
      const start = source.buffered.start(i), end = source.buffered.end(i);
      if (video.currentTime < start || end - video.currentTime > 6) {
        video.currentTime = Math.max(start, end - 1);
      }
      if (!started) {
        // Playback may need several frames before the promise resolves.
        // Keep reading instead of waiting for playback inside the feed loop.
        started = true;
        video.play().catch(() => {
          if (!mediaSignal.aborted) { message('Нажмите на видео для запуска'); video.controls = true; }
        });
      }
      if (video.currentTime > 12 && source.buffered.start(0) < video.currentTime - 12) {
        source.remove(0, video.currentTime - 8);
        await waitFor(source, 'updateend', mediaSignal);
      }
      kick();
    }
  } catch (e) {
    if (e.name === 'NotSupportedError') decoderFailure = true;
  } finally {
    if (video.error && [3,4].includes(video.error.code)) decoderFailure = true;
    cancel();
    clearTimeout(deadline);
    video.removeEventListener('error', cancel);
    signal.removeEventListener('abort', cancel);
    if (video.getAttribute('src') === url) {
      video.pause();
      video.removeAttribute('src');
      video.load();
    }
    URL.revokeObjectURL(url);
  }
  if (signal.aborted) return;
  if (decoderFailure) return fallback(signal);
  message('Ожидание потока…');
  const retry = setTimeout(() => {
    signal.removeEventListener('abort', stop);
    if (!signal.aborted) playStream(video, camera, signal, message, refresh, fallback);
  }, 2500);
  function stop() { clearTimeout(retry); }
  signal.addEventListener('abort', stop, {once:true});
}

function swipes(node, step, signal) {
  let touch;
  node.addEventListener('touchstart', e => {
    touch = e.touches.length === 1 ? e.touches[0] : null;
  }, {signal, passive:true});
  node.addEventListener('touchend', e => {
    if (!touch || e.touches.length) return;
    const dx = e.changedTouches[0].clientX - touch.clientX;
    const dy = e.changedTouches[0].clientY - touch.clientY;
    if (Math.abs(dx) > 60 && Math.abs(dx) > Math.abs(dy) * 2) step(dx < 0 ? 1 : -1);
    touch = null;
  }, {signal, passive:true});
}
function focusPlayer(ctx, cam, step) {
  const {el, action, btn, signal, status, modes, stamp, navigate, state} = ctx;
  const video = el('video', {autoplay:true, muted:true, playsinline:true, 'aria-label':cam.name});
  video.muted = true;
  const shot = el('canvas', {hidden:true, 'aria-label':'Снимки с камеры'});
  const stream = el('div', {class:'screen'}, video, shot);
  const note = el('div', {class:'screen-note'});
  const badge = el('span', {class:'badge'});
  const details = el('small', {class:'frame-info'});
  const rec = el('span', {class:'rec'}, 'Запись');
  const title = el('div', {class:'screen-top'}, badge, rec);
  stream.append(note, title);
  const scale = el('output', {}, '1×');
  const minus = action('minus', 'Уменьшить', () => zoom(-0.5));
  const plus = action('add', 'Увеличить', () => zoom(0.5));
  let amount = 1;
  function zoom(delta) {
    amount = Math.max(1, Math.min(4, amount + delta));
    scale.textContent = amount + '×';
    minus.disabled = amount === 1;
    plus.disabled = amount === 4;
    video.style.transform = shot.style.transform = 'scale(' + amount + ')';
  }
  zoom(0);
  swipes(stream, step, signal);
  const full = action('full', 'Полный экран', async () => {
    try {
      if (document.fullscreenElement) await document.exitFullscreen();
      else if (stream.requestFullscreen) await stream.requestFullscreen();
      else if (video.webkitEnterFullscreen) video.webkitEnterFullscreen();
      else throw new Error();
    } catch { ctx.toast('Браузер не поддерживает полный экран'); }
  });
  const exit = action('full', 'Выйти из полного экрана', () => document.exitFullscreen(), 'exit-full');
  stream.append(exit);
  const left = action('prev', 'Предыдущая камера', () => step(-1));
  const right = action('next', 'Следующая камера', () => step(1));
  left.disabled = right.disabled = state.cameras.length < 2;
  const archive = btn(el('span',{},'Архив'), () => navigate('archive'), 'archive', 'go-archive');
  archive.setAttribute('aria-label','Перейти в архив');
  const controls = el('div', {class:'player-controls live-controls'},
    el('div', {class:'row tight'}, left, right),
    el('div', {class:'row tight'}, minus, scale, plus, full),
    archive);
  const player = el('section', {class:'player'}, stream,
    el('div', {class:'player-info'}, el('h2', {}, cam.name), details), controls);
  let caption = 'Подключение…';
  function update() {
    const c = ctx.current();
    const online = !state.offline && (c.status === 'online' || c.status === 'storage');
    note.textContent = online ? caption : status(c);
    badge.textContent = c.status === 'online' && !state.offline && !caption && !c.detector_fallback ? 'Эфир' : status(c);
    if (video.hidden && online && !c.detector_fallback) badge.textContent = 'Снимки';
    badge.classList.toggle('good', online && c.status !== 'storage' && !caption);
    rec.hidden = !online || !c.recording;
    const resolution = c.width && c.height && (c.width + ' × ' + c.height);
    const frame = video.hidden ? shotTime && 'Снимок ' + stamp(shotTime) : c.last_frame && 'Кадр ' + stamp(c.last_frame);
    details.textContent = [video.hidden && 'Браузер не воспроизводит поток. Показаны снимки.', resolution, modes[c.mode], frame,
      c.last_saved && 'Запись ' + stamp(c.last_saved)].filter(Boolean).join(' · ');
  }
  // Only decode snapshots when this browser cannot play the original format.
  // The thumbnail can reuse the decoded frame, avoiding a second polling loop.
  let shotTime = null;
  function message(text) { caption = text; update(); }
  function snapshots(abort) {
    if (abort.aborted) return;
    video.hidden = true;
    shot.hidden = false;
    message('Загрузка снимка…');
    let timer;
    abort.addEventListener('abort', () => clearTimeout(timer), {once:true});
    async function read() {
      if (abort.aborted) return;
      try {
        const {blob, time} = await ctx.request(resource(cam,'snapshot'), {binary:true, signal:abort, timeout:5500});
        const bmp = await createImageBitmap(blob);
        try {
          if (abort.aborted) return;
          shot.width = bmp.width;
          shot.height = bmp.height;
          shot.getContext('2d').drawImage(bmp,0,0);
          shotTime = time || Date.now();
          message('');
        } finally { bmp.close(); }
      } catch {
        if (!abort.aborted) message('Снимок недоступен');
      }
      if (!abort.aborted) timer = setTimeout(read, 1000);
    }
    read();
  }
  video.onplaying = () => { if (!video.hidden) message(''); };
  video.onwaiting = () => { if (!video.hidden) message('Ожидание кадра…'); };
  return {player, update, snapshot() {
    return video.hidden && shotTime ? {frame:shot, time:shotTime} : null;
  }, start(abort) {
    video.hidden = false;
    shot.hidden = true;
    shotTime = null;
    message('Подключение…');
    playStream(video, cam, abort, message, ctx.refresh, snapshots);
  }};
}

export function liveView(ctx) {
  const {root, el, signal, state, preference, action, btn, ordered, navigate, current, render, icon} = ctx;
  const layout = state.prefs.layout || 'focus';
  const single = ['one','focus'].includes(layout);
  const active = current();
  const all = ordered();
  const favorites = all.filter(c => state.prefs.favorites?.includes(c.id));
  const selected = state.prefs.onlyFavorites && favorites.length && favorites.includes(active);
  const cameras = selected ? favorites : all;
  function step(direction) {
    const idx = cameras.indexOf(active);
    const next = idx < 0 ? 0 : (idx + direction + cameras.length) % cameras.length;
    navigate('live', cameras[next].id);
  }
  document.addEventListener('keydown', e => {
    if (e.altKey || e.ctrlKey || e.metaKey || document.querySelector('dialog') ||
        e.target.closest('input,select,textarea,video')) return;
    if (['ArrowLeft','ArrowRight'].includes(e.key)) {
      e.preventDefault();
      step(e.key === 'ArrowLeft' ? -1 : 1);
    }
  }, {signal});
  const options = {focus:'Эфир с миниатюрами', one:'Одна камера', two:'Две камеры', four:'Четыре камеры', all:'Все камеры'};
  const layouts = Object.entries(options).map(([id,title]) => {
    const button = action(id, title, () => { preference('layout', id); render(); });
    button.setAttribute('aria-pressed', String(layout === id));
    return button;
  });
  const star = action('star', 'Только избранные', () => {
    if (!favorites.length) { ctx.toast('Отметьте избранные камеры в разделе «Система».'); return; }
    preference('onlyFavorites', !selected);
    if (!selected && !favorites.includes(active)) navigate('live', favorites[0].id);
    else render();
  });
  star.setAttribute('aria-pressed', String(Boolean(selected)));
  const count = el('span', {class:'count', title:'В сети / всего'});
  const chooser = el('div', {class:'row tight segmented'}, layouts);
  root.append(el('div', {class:'row between live-bar'}, el('div', {class:'row'}, star, count), chooser));

  const main = single && focusPlayer(ctx, active, step);
  const n = ({two:2, four:4})[layout];
  const start = Math.max(0, cameras.indexOf(active));
  const shown = n ? cameras.slice(start).concat(cameras.slice(0,start)).slice(0,n) :
    layout === 'one' ? [] : cameras;
  const cards = shown.map(cam => {
    const image = el('canvas', {width:320,height:180});
    const note = el('span', {class:'screen-note'}, 'Загрузка…');
    const time = el('span', {class:'shot-time'});
    const frame = el('div', {class:'shot'}, image, note, time);
    const dot = el('span', {class:'dot'});
    const card = btn([frame, el('div', {class:'camera-title'}, dot, el('span', {class:'truncate'}, cam.name))], () => {
      if (!single) preference('layout', 'focus');
      navigate('live', cam.id);
    }, null, 'tile');
    card.setAttribute('aria-pressed', String(active === cam));
    let received;
    function update() {
      const c = state.cameras.find(x => x.id === cam.id);
      if (!c) return;
      dot.classList.toggle('good', !state.offline && c.status === 'online');
      dot.title = ctx.status(c);
      if (state.offline || c.status !== 'online') {
        note.textContent = ctx.status(c);
        time.textContent = received || (c.last_frame ? ctx.stamp(c.last_frame) : '');
      }
    }
    async function load(signal) {
      try {
        const cached = main && cam.id === active.id && main.snapshot();
        const {blob, time:ms} = cached || await ctx.request(resource(cam,'snapshot'), {binary:true, signal, timeout:5500});
        const bmp = cached ? cached.frame : await createImageBitmap(blob);
        if (!signal.aborted) {
          image.width = Math.min(960, bmp.width);
          image.height = Math.round(image.width * bmp.height / bmp.width);
          image.getContext('2d').drawImage(bmp,0,0,image.width,image.height);
          time.textContent = received = ctx.stamp(ms || Date.now());
          note.textContent = '';
          update();
        }
        if (!cached) bmp.close();
      } catch {
        if (!signal.aborted) { note.textContent = 'Снимок недоступен'; update(); }
      }
    }
    return {card, load, update};
  });
  const grid = el('div', {class:'grid ' + layout}, cards.map(c => c.card));
  if (main) {
    root.append(el('div', {class:layout === 'focus' ? 'monitor' : 'single'}, main.player, cards.length ? grid : null));
  } else {
    root.append(grid, el('div', {class:'row wrap between legend'},
      el('small', {}, 'Снимки · время получения'),
      el('div', {class:'row'}, action('prev','Предыдущая камера',() => step(-1)), action('next','Следующая камера',() => step(1)))));
    swipes(grid, step, signal);
  }
  let media;
  function visibility() {
    media?.abort();
    if (document.hidden || signal.aborted) return;
    media = new AbortController();
    const streamSignal = media.signal;
    if (main) main.start(streamSignal);
    async function updateShots() {
      // Limit parallel decodes and network requests for larger layouts.
      for (let i=0; i<cards.length && !streamSignal.aborted; i+=3)
        await Promise.all(cards.slice(i,i+3).map(c => c.load(streamSignal)));
      if (streamSignal.aborted) return;
      const timer = setTimeout(() => {
        streamSignal.removeEventListener('abort', clear);
        updateShots();
      }, 2500);
      function clear() { clearTimeout(timer); }
      streamSignal.addEventListener('abort', clear, {once:true});
    }
    if (cards.length) updateShots();
  }
  signal.addEventListener('abort', visibility, {once:true});
  document.addEventListener('visibilitychange', visibility, {signal});
  visibility();
  function update() {
    const online = state.cameras.filter(c => c.status === 'online').length;
    count.replaceChildren(icon('live'), state.offline ? '—' : online + ' / ' + state.cameras.length);
    main && main.update();
    cards.forEach(c => c.update());
  }
  update();
  return {update};
}

function covered(x, y, points) {
  let inside = false;
  for (let i=0, j=points.length-1; i<points.length; j=i++) {
    const [a,b] = points[i], [c,d] = points[j];
    if ((b > y) !== (d > y) && x < (c-a) * (y-b) / (d-b) + a) inside = !inside;
  }
  return inside;
}

export function zoneEditor({camera, signal, request, el, btn, field, stamp}) {
  const zones = structuredClone(camera?.zones || []);
  const points = [];
  const sensitivity = el('input', {type:'range', min:1, max:100, value:camera?.sensitivity ?? 50});
  const value = el('output', {}, sensitivity.value);
  const title = el('span', {}, 'Чувствительность · ', value);
  const node = el('details', {}, el('summary', {}, 'Зоны движения'));
  const read = () => {
    if (zones.length > 16 || zones.some(z => z.length > 128))
      throw new Error('Допустимо 16 зон и не более 128 вершин в каждой.');
    if (points.length) throw new Error('Завершите или отмените новую зону.');
    return {zones, sensitivity:+sensitivity.value};
  };
  if (!camera) {
    sensitivity.oninput = () => { value.textContent = sensitivity.value; };
    node.append(field(title,sensitivity), el('p',{},'Сохраните камеру. Когда появится изображение, откройте настройки и нарисуйте зоны.'));
    return {node, read};
  }
  const canvas = el('canvas', {class:'zone', width:640, height:360, tabindex:'0',
    'aria-label':'Стрелками перемещайте точку по кадру. Enter добавляет вершину.'});
  const g = canvas.getContext('2d');
  const message = el('small', {role:'status'});
  const preview = el('small', {role:'status'});
  const cursor = [0.5, 0.5];
  let bitmap, previous, timer, testing = false, loading = false;
  const finish = btn('Завершить зону', () => { zones.push(points.splice(0)); draw(); }, 'check');
  const undo = btn('Отменить точку', () => { points.pop(); draw(); });
  const remove = btn('Удалить последнюю зону', () => { zones.pop(); draw(); });
  const test = btn('Проверить движение', () => {
    testing = !testing;
    test.textContent = testing ? 'Остановить' : 'Проверить движение';
    if (testing) load();
    else { preview.textContent = ''; previous = null; clearTimeout(timer); }
  });
  const counter = el('small', {});
  function draw() {
    previous = null;
    paint();
  }
  function paint() {
    const {width:w, height:h} = canvas;
    if (bitmap) g.drawImage(bitmap, 0, 0, w, h);
    finish.disabled = points.length < 3;
    undo.disabled = points.length === 0;
    remove.disabled = zones.length === 0;
    test.disabled = !bitmap;
    counter.textContent = zones.length ? 'Зон в кадре · ' + zones.length : 'Движение во всём кадре';
    for (const shape of [...zones, points]) {
      if (!shape.length) continue;
      g.beginPath();
      for (const [x,y] of shape) g.lineTo(x*w, y*h);
      if (shape !== points) g.closePath();
      g.lineWidth = 3;
      g.strokeStyle = shape === points ? '#ffca76' : '#52e5c4';
      g.stroke();
      g.fillStyle = '#52e5c433';
      g.fill();
      g.fillStyle = '#ffca76';
      if (shape === points) {
        for (const [x,y] of shape) g.fillRect(x*w-4, y*h-4, 8, 8);
      }
    }
    if (document.activeElement === canvas) {
      g.strokeStyle = 'white';
      g.lineWidth = 2;
      g.strokeRect(cursor[0]*w-7,cursor[1]*h-7,14,14);
    }
  }
  canvas.onclick = e => {
    if (!bitmap) return;
    cursor[0] = e.offsetX / canvas.clientWidth;
    cursor[1] = e.offsetY / canvas.clientHeight;
    points.push([...cursor]);
    draw();
  };
  canvas.onfocus = canvas.onblur = paint;
  canvas.onkeydown = e => {
    if (!bitmap || !['Enter','ArrowLeft','ArrowUp','ArrowDown','ArrowRight'].includes(e.key)) return;
    e.preventDefault();
    if (e.key === 'Enter') { points.push([...cursor]); draw(); return; }
    const idx = ['ArrowLeft','ArrowRight'].includes(e.key) ? 0 : 1;
    const sign = ['ArrowUp','ArrowLeft'].includes(e.key) ? -1 : 1;
    cursor[idx] = Math.min(1, Math.max(0, cursor[idx] + sign * (e.shiftKey ? 0.05 : 0.01)));
    paint();
  };
  sensitivity.oninput = () => { value.textContent = sensitivity.value; draw(); };

  const surface = el('canvas', {width:160,height:120}).getContext('2d',{willReadFrequently:true});
  function compare() {
    surface.drawImage(bitmap,0,0,160,120);
    const pixels = surface.getImageData(0,0,160,120).data;
    const gray = new Uint8Array(160*120);
    for (let i=0; i<gray.length; i++) gray[i] = 0.299*pixels[4*i] + 0.587*pixels[4*i+1] + 0.114*pixels[4*i+2];
    let best = 0;
    if (previous) {
      for (const area of (zones.length ? zones : [null])) {
        let total = 0, changes = 0;
        for (let i=0; i<gray.length; i++) {
          if (area && !covered((i%160+0.5)/160, (Math.floor(i/160)+0.5)/120, area)) continue;
          total++;
          if (Math.abs(gray[i]-previous[i]) > 24) changes++;
        }
        if (total) best = Math.max(best, changes*100/total);
      }
      const moved = best >= (101 - Number(sensitivity.value)) / 10;
      preview.textContent = (moved ? 'Есть движение' : 'Нет движения') + ' · изменилось примерно ' + best.toFixed(1) + '% кадра в зоне';
    }
    previous = gray;
  }
  async function load() {
    if (loading || document.hidden || !node.open || signal.aborted) return;
    loading = true;
    clearTimeout(timer);
    try {
      const shot = await request(resource(camera,'snapshot'), {binary:true, signal});
      const next = await createImageBitmap(shot.blob);
      if (signal.aborted) { next.close(); return; }
      bitmap?.close();
      bitmap = next;
      canvas.height = Math.round(bitmap.height * canvas.width / bitmap.width);
      paint();
      message.textContent = 'Кадр ' + stamp(shot.time || Date.now());
      if (testing) compare();
    } catch { message.textContent = 'Не удалось получить свежий кадр'; }
    finally {
      loading = false;
      if (testing && !signal.aborted) timer = setTimeout(load,500);
    }
  }
  node.append(el('div', {class:'stack'}, field(title,sensitivity),
    el('p',{},'Отметьте на снимке не менее трёх вершин. Без зон детектор проверяет весь кадр.'),
    canvas, el('div', {class:'row wrap between'}, counter, message),
    el('div', {class:'row wrap'}, finish, undo, remove),
    el('div', {class:'row wrap'}, btn('Обновить кадр', load, 'refresh'), test),
    preview, el('small',{},'Проверка по снимкам приблизительная. Она не включает запись.')));
  node.ontoggle = () => { if (node.open) load(); else clearTimeout(timer); };
  document.addEventListener('visibilitychange', load, {signal});
  signal.addEventListener('abort', () => { bitmap?.close(); clearTimeout(timer); }, {once:true});
  draw();
  return {node, read};
}
