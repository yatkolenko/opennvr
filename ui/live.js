const resource = (cam, kind) => 'cameras/' + encodeURIComponent(cam.id) + '/' + kind;

// Expand the existing player in place. A Home Screen app can fill its
// viewport even without the Fullscreen API, including when showing JPEGs.
export function fullscreen({action, signal}, surface, label = 'На весь экран') {
  const enter = action('full', label, open, 'enter-full');
  const exit = action('close', 'Выйти из полного экрана', close, 'exit-full');
  surface.append(exit);
  const background = [];
  let position;
  async function open() {
    if (position || signal.aborted) return;
    position = [window.scrollX, window.scrollY];
    // Keep out-of-view navigation out of the tab order in the fallback.
    for (let node = surface; node !== document.body; node = node.parentElement) {
      for (const other of node.parentElement.children) {
        if (other !== node && other instanceof HTMLElement && !other.inert) {
          other.inert = true;
          background.push(other);
        }
      }
    }
    document.documentElement.classList.add('video-open');
    surface.classList.add('is-full');
    exit.focus({preventScroll:true});
    if (document.fullscreenEnabled && surface.requestFullscreen) {
      try {
        await surface.requestFullscreen();
        if (!position && document.fullscreenElement === surface) await document.exitFullscreen();
      } catch { /* The in-app player is already expanded. */ }
    }
  }
  function close() {
    if (!position) return;
    if (document.fullscreenElement === surface) document.exitFullscreen().catch(() => {});
    surface.classList.remove('is-full');
    document.documentElement.classList.remove('video-open');
    for (const other of background) other.inert = false;
    background.length = 0;
    if (!signal.aborted) {
      window.scrollTo(...position);
      enter.focus({preventScroll:true});
    }
    position = null;
  }
  surface.addEventListener('fullscreenchange', () => {
    if (document.fullscreenElement !== surface) close();
  }, {signal});
  document.addEventListener('keydown', event => {
    if (position && event.key === 'Escape' && !document.querySelector('dialog[open]')) close();
  }, {signal});
  signal.addEventListener('abort', close, {once:true});
  return enter;
}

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
  const full = fullscreen(ctx, stream, 'Полный экран');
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
    el('div', {class:'player-info'},
      el('div', {class:'grow'}, el('h2', {}, cam.name), details),
      state.user.admin && btn('Зоны движения', () => ctx.cameraEditor(cam, 'zones'), 'zone', 'zone-link')),
    controls);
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
    const gallery = el('div', {class:'live-grid'}, grid);
    root.append(gallery, el('div', {class:'row wrap between legend'},
      el('small', {}, 'Снимки · время получения'),
      el('div', {class:'row'}, action('prev','Предыдущая камера',() => step(-1)),
        action('next','Следующая камера',() => step(1)), fullscreen(ctx, gallery, 'Полный экран'))));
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

export function zoneEditor({camera, signal, request, el, btn, field, stamp, select}) {
  const zones = structuredClone(camera?.zones || []);
  const draft = [];
  const sensitivity = el('input', {type:'range', min:1, max:100, value:camera?.sensitivity ?? 50});
  const value = el('output', {}, sensitivity.value);
  const title = el('span', {}, 'Чувствительность · ', value);
  const exposure = el('input', {type:'checkbox', checked:!!camera?.local_exposure});
  const lightFilter = el('label', {class:'check'}, exposure, 'Фильтровать резкие перепады освещения');
  const filterHint = el('small', {}, 'При резком изменении яркости почти всего кадра сравнивать освещение по участкам. Движение на фоне вспышки можно пропустить.');
  const headlights = el('input', {type:'checkbox', checked:!!camera?.headlight_filter, disabled:!zones.length,
    'aria-describedby':'headlight-hint'});
  const headlightFilter = el('label', {class:'check'}, headlights, 'Фильтровать свет фар');
  const headlightHint = el('small', {id:'headlight-hint'}, 'Работает только с выделенными зонами. Если за границей зоны резко меняется свет, фильтр отсеивает общее осветление или затемнение внутри. При вспышке можно пропустить движение.');
  const node = el('details', {}, el('summary', {}, 'Зоны движения'));
  // Like the detector, require at least one sample centre inside the polygon.
  function includesSample(points) {
    for (let y=0; y<120; y++) {
      for (let x=0; x<160; x++) if (covered((x+0.5)/160, (y+0.5)/120, points)) return true;
    }
    return false;
  }
  function read() {
    if (draft.length) throw new Error('Завершите или отмените новую зону.');
    const invalid = zones.findIndex(z => !includesSample(z));
    if (invalid >= 0) throw new Error('Зона ' + (invalid+1) + ' слишком узкая. Раздвиньте вершины.');
    return {zones, sensitivity:+sensitivity.value, local_exposure:exposure.checked, headlight_filter:headlights.checked};
  }
  if (!camera) {
    sensitivity.oninput = () => { value.textContent = sensitivity.value; };
    node.append(field(title,sensitivity), lightFilter, filterHint, headlightFilter, headlightHint,
      el('p',{},'Сохраните камеру. Когда появится изображение, откройте «Зоны движения» у этой камеры.'));
    return {node, read};
  }
  const canvas = el('canvas', {class:'zone', width:640, height:360, tabindex:'0',
    'aria-label':'Контур зоны. Стрелки перемещают точку, клавиша ввода добавляет или выбирает следующую вершину.'});
  const g = canvas.getContext('2d');
  const message = el('small', {role:'status'});
  const preview = el('small', {role:'status'});
  const hint = el('small', {});
  const error = el('small', {class:'error', role:'alert'});
  const cursor = [0.5, 0.5];
  let bitmap, previous, timer, testing = false, loading = false, attempts = 0;
  let zone = zones.length ? 0 : -1, vertex = 0, drag;
  const active = () => zones[zone];
  const undoStack = [];
  function remember() {
    if (undoStack.length >= 24) undoStack.shift();
    undoStack.push(structuredClone({zones, draft, zone, vertex}));
  }
  const picker = select('Зона движения', {}, '', e => {
    zone = Number(e.target.value);
    vertex = 0;
    draw();
  });
  const pointPicker = select('Вершина', {}, '', e => {
    vertex = Number(e.target.value);
    paint();
  });
  const add = btn('Новая зона', () => { zone = -1; draw(); }, 'add');
  const finish = btn('Завершить зону', () => {
    if (!includesSample(draft)) {
      error.textContent = 'Зона слишком узкая. Раздвиньте вершины.';
      return;
    }
    remember();
    zones.push(draft.splice(0));
    zone = zones.length - 1;
    vertex = 0;
    draw();
  }, 'check');
  const cancel = btn('Отменить зону', () => {
    remember();
    draft.length = 0;
    zone = zones.length - 1;
    vertex = 0;
    draw();
  });
  const undo = btn('Отменить шаг', () => {
    const saved = undoStack.pop();
    if (!saved) return;
    zones.splice(0,zones.length,...saved.zones);
    draft.splice(0,draft.length,...saved.draft);
    zone = saved.zone;
    vertex = saved.vertex;
    draw();
  });
  const remove = btn('Удалить зону', () => {
    remember();
    zones.splice(zone,1);
    zone = Math.min(zone, zones.length-1);
    vertex = 0;
    draw();
  });
  const insertVertex = btn('Добавить вершину', () => {
    remember();
    const shape = active();
    const [x,y] = shape[vertex], [a,b] = shape[(vertex+1)%shape.length];
    shape.splice(++vertex,0,[(x+a)/2,(y+b)/2]);
    draw();
  });
  const dropVertex = btn('Удалить вершину', () => {
    remember();
    active().splice(vertex,1);
    vertex = Math.min(vertex, active().length-1);
    draw();
  });
  const test = btn('Проверить движение', () => {
    testing = !testing;
    test.textContent = testing ? 'Остановить' : 'Проверить движение';
    if (testing) load();
    else { preview.textContent = ''; previous = null; clearTimeout(timer); }
  });
  const counter = el('small', {});
  const x = el('input', {type:'number', min:0, max:100, step:'any'});
  const y = el('input', {type:'number', min:0, max:100, step:'any'});
  const precise = el('details', {}, el('summary', {}, 'Точная настройка вершин'),
    pointPicker, el('div', {class:'pair'}, field('Слева, %', x), field('Сверху, %', y)),
    el('div', {class:'row wrap'}, insertVertex, dropVertex));
  [x,y].forEach((input,i) => {
    input.onchange = () => {
      if (!input.value || !input.validity.valid) { paint(); return; }
      remember();
      active()[vertex][i] = Number(input.value)/100;
      draw();
    };
  });
  function options(menu, items, prefix) {
    menu.replaceChildren(...items.map((_,i) => el('option', {value:i}, prefix + (i+1))));
  }
  function draw() {
    previous = null;
    preview.textContent = error.textContent = '';
    if (testing && draft.length) test.click();
    options(picker,zones,'Зона ');
    if (zone < 0) picker.append(el('option', {value:-1}, 'Новая зона'));
    picker.value = zone;
    picker.disabled = !!draft.length;
    picker.hidden = !zones.length;
    headlights.disabled = !zones.length;
    add.disabled = zones.length >= 16;
    add.hidden = remove.hidden = precise.hidden = !active();
    finish.hidden = cancel.hidden = !!active();
    finish.disabled = draft.length < 3;
    cancel.disabled = !draft.length && !zones.length;
    undo.disabled = !undoStack.length;
    if (active()) {
      options(pointPicker,active(),'Вершина ');
      insertVertex.disabled = active().length >= 128;
      dropVertex.disabled = active().length <= 3;
    }
    counter.textContent = draft.length ? 'Вершин · ' + draft.length :
      zones.length ? 'Зон в кадре · ' + zones.length : 'Движение во всём кадре';
    hint.textContent = active() ? 'Перетаскивайте вершины выбранной зоны. Можно задать их положение в процентах ниже.' :
      'Отметьте на снимке не менее трёх точек и нажмите «Завершить зону». Без зон детектор проверяет весь кадр.';
    paint();
  }
  function paint() {
    const {width:w, height:h} = canvas;
    g.clearRect(0,0,w,h);
    if (bitmap) g.drawImage(bitmap, 0, 0, w, h);
    test.disabled = !bitmap || !!draft.length;
    if (active()) {
      pointPicker.value = vertex;
      for (const [i,input] of [x,y].entries()) {
        if (document.activeElement !== input) input.value = Math.round(active()[vertex][i]*10000)/100;
      }
    }
    for (const shape of [...zones, draft]) {
      if (!shape.length) continue;
      const selected = shape === active() || shape === draft;
      g.beginPath();
      for (const [px,py] of shape) g.lineTo(px*w, py*h);
      if (shape !== draft) g.closePath();
      g.lineWidth = 3;
      g.strokeStyle = selected ? '#ffca76' : '#52e5c4';
      g.stroke();
      g.fillStyle = selected ? '#ffca7633' : '#52e5c433';
      g.fill('evenodd');
      if (!selected) continue;
      shape.forEach(([px,py],i) => {
        g.beginPath();
        g.arc(px*w, py*h, shape === active() && vertex === i ? 10 : 7, 0, Math.PI*2);
        g.fillStyle = shape === active() && vertex === i ? '#ffffff' : '#ffca76';
        g.fill();
        g.lineWidth = 2;
        g.strokeStyle = '#12202a';
        g.stroke();
      });
    }
    if (document.activeElement === canvas && !active()) {
      g.strokeStyle = 'white';
      g.lineWidth = 2;
      g.strokeRect(cursor[0]*w-7,cursor[1]*h-7,14,14);
    }
  }
  const clamp = n => Math.min(1,Math.max(0,n));
  function point(e) {
    const rect = canvas.getBoundingClientRect();
    return [clamp((e.clientX-rect.left)/rect.width),clamp((e.clientY-rect.top)/rect.height)];
  }
  function addPoint(p) {
    if (draft.length === 128) { error.textContent = 'В одной зоне может быть до 128 вершин.'; return; }
    remember();
    draft.push(p);
    draw();
  }
  canvas.onpointerdown = e => {
    if (!bitmap || !e.isPrimary || e.button !== 0) return;
    const [px,py] = point(e);
    cursor.splice(0,2,px,py);
    const shape = active() || draft;
    let distance = e.pointerType === 'touch' ? 22 : 14, index = -1;
    shape.forEach(([a,b],i) => {
      const d = Math.hypot((px-a)*canvas.clientWidth, (py-b)*canvas.clientHeight);
      if (d < distance) { distance = d; index = i; }
    });
    if (index >= 0) {
      if (active()) vertex = index;
      drag = {id:e.pointerId, index, shape, moved:false};
      canvas.setPointerCapture(e.pointerId);
      paint();
    } else if (!active()) addPoint([px,py]);
    else {
      const hit = zones.findIndex(z => covered(px,py,z));
      if (hit !== -1 && hit !== zone) { zone = hit; vertex = 0; draw(); }
    }
  };
  canvas.onpointermove = e => {
    if (drag?.id !== e.pointerId) return;
    if (!drag.moved) { remember(); drag.moved = true; }
    drag.shape[drag.index] = point(e);
    previous = null;
    preview.textContent = '';
    paint();
  };
  canvas.onlostpointercapture = () => { if (drag?.moved) draw(); drag = null; };
  canvas.onfocus = canvas.onblur = paint;
  canvas.onkeydown = e => {
    if (!bitmap || !['Enter','ArrowLeft','ArrowUp','ArrowDown','ArrowRight'].includes(e.key)) return;
    e.preventDefault();
    if (e.key === 'Enter') {
      if (!active()) addPoint([...cursor]);
      else { vertex = (vertex+1)%active().length; paint(); }
      return;
    }
    const idx = ['ArrowLeft','ArrowRight'].includes(e.key) ? 0 : 1;
    const sign = ['ArrowUp','ArrowLeft'].includes(e.key) ? -1 : 1;
    if (active() && !e.repeat) remember();
    const p = active() ? active()[vertex] : cursor;
    p[idx] = clamp(p[idx] + sign * (e.shiftKey ? 0.05 : 0.01));
    draw();
  };
  sensitivity.oninput = () => { value.textContent = sensitivity.value; draw(); };

  const surface = el('canvas', {width:160,height:120}).getContext('2d',{willReadFrequently:true});
  // Match the recorder's exposure estimate on the preview grid. A JPEG
  // snapshot is an approximation of the detector's original luma plane.
  function exposureShift(before, after) {
    const histogram = new Uint16Array(511);
    let darker = 0, brighter = 0, cumulative = 0;
    for (let i=0; i<after.length; i++) {
      const delta = after[i]-before[i];
      histogram[delta+255]++;
      if (delta >= 8) brighter++;
      if (delta <= -8) darker++;
    }
    const aligned = Math.max(brighter,darker)*10;
    if (aligned < after.length*7) return 0;
    if (exposure.checked && aligned >= after.length*9) {
      const patch = new Int16Array(400);
      const direction = brighter > darker ? 1 : -1;
      for (let y=0; y<120; y+=20) for (let x=0; x<160; x+=20) {
        const index = k => (y+Math.floor(k/20))*160+x+k%20;
        for (let k=0; k<400; k++) patch[k] = after[index(k)]-before[index(k)];
        const median = patch.sort()[200];
        if (median*direction < 8 || patch.filter(d => Math.abs(d-median)<=14).length <= 200) continue;
        for (let k=0; k<400; k++) {
          const i = index(k);
          if (Math.abs(after[i]-before[i]-median)<=24) before[i] = after[i];
        }
      }
    }
    for (let i=0; i<histogram.length; i++) {
      cumulative += histogram[i];
      if (cumulative <= after.length/2) continue;
      const count = histogram.subarray(Math.max(0,i-14), i+15).reduce((a,b) => a+b, 0);
      return count*2 > after.length ? i-255 : 0;
    }
    return 0;
  }
  function broadChangeOutside(inside, before, after) {
    const tiles = new Uint16Array(12);
    let changes = 0, widespread = 0;
    for (let i=0; i<after.length; i++) {
      if (inside[i] || Math.abs(after[i]-before[i]) <= 16) continue;
      changes++;
      const tile = Math.floor(i/(160*40))*4 + Math.floor((i%160)/40);
      if (++tiles[tile] === 80) widespread++;
    }
    return changes*100 >= 6*after.length && widespread >= 3;
  }
  function compare() {
    surface.drawImage(bitmap,0,0,160,120);
    const pixels = surface.getImageData(0,0,160,120).data;
    const gray = new Uint8Array(160*120);
    for (let i=0; i<gray.length; i++) gray[i] = 0.299*pixels[4*i] + 0.587*pixels[4*i+1] + 0.114*pixels[4*i+2];
    let best = 0;
    if (previous) {
      const shift = exposureShift(previous, gray);
      // Mark the union while counting each zone independently. Changes
      // outside all zones can veto a flash but never trigger motion.
      const inside = headlights.checked && zones.length ? new Uint8Array(gray.length) : null;
      let moved = false, possibleFlash = false;
      for (const area of (zones.length ? zones : [null])) {
        let total = 0, brighter = 0, darker = 0;
        for (let i=0; i<gray.length; i++) {
          if (area && !covered((i%160+0.5)/160, (Math.floor(i/160)+0.5)/120, area)) continue;
          if (inside) inside[i] = 1;
          total++;
          const predicted = Math.min(255,Math.max(0,previous[i]+shift));
          if (Math.abs(gray[i]-previous[i]) <= 24 || Math.abs(gray[i]-predicted) <= 24) continue;
          if (gray[i] > previous[i]) brighter++;
          else darker++;
        }
        if (!total) continue;
        const changes = brighter + darker;
        best = Math.max(best, changes*100/total);
        const required = Math.ceil(total*(101-Number(sensitivity.value))/1000);
        if (changes < required) continue;
        const minority = Math.min(brighter,darker);
        if (inside && minority*5 <= changes && minority*3 < required) possibleFlash = true;
        else moved = true;
      }
      const suppressed = possibleFlash && broadChangeOutside(inside, previous, gray);
      if (possibleFlash && !suppressed) moved = true;
      preview.textContent = (moved ? 'Есть движение' : 'Нет движения') + ' · изменилось примерно ' + best.toFixed(1) + '% кадра в зоне'
        + (shift ? ' · учтён перепад яркости' : '') + (suppressed ? ' · учтён свет фар' : '');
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
    } catch {
      message.textContent = camera.paused ? 'Камера отключена' :
        bitmap ? 'Не удалось обновить кадр' : 'Ждём кадр от камеры…';
    } finally {
      loading = false;
      if (node.open && !document.hidden && !signal.aborted) {
        if (testing) timer = setTimeout(load,500);
        else if (!bitmap && !camera.paused) timer = setTimeout(load, ++attempts < 4 ? 1000 : 5000);
      }
    }
  }
  node.append(el('div', {class:'stack zone-options'},
    el('div', {class:'row wrap between'}, picker, add),
    hint, canvas,
    el('div', {class:'row wrap between'}, counter, message), error,
    el('div', {class:'row wrap'}, finish, undo, cancel, remove), precise,
    field(title,sensitivity), lightFilter, filterHint, headlightFilter, headlightHint,
    el('div', {class:'row wrap'}, btn('Обновить кадр', load, 'refresh'), test),
    preview, el('small',{},'Проверка по снимкам приблизительная. Она не включает запись.')));
  node.ontoggle = () => { if (node.open) load(); else clearTimeout(timer); };
  document.addEventListener('visibilitychange', load, {signal});
  signal.addEventListener('abort', () => { bitmap?.close(); clearTimeout(timer); }, {once:true});
  draw();
  return {node, read};
}
