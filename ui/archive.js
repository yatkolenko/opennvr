function query(camera, [from,to]) {
  return '?' + new URLSearchParams({camera, from, to});
}
function videoUrl(id) { return './api/video/' + encodeURIComponent(id); }
function rangeLabel(ctx, item) {
  return ctx.stamp(item.start) + ' – ' + (item.end ? ctx.stamp(item.end) : 'сейчас');
}
function release(video) {
  video.pause();
  video.removeAttribute('src');
  video.load();
}
function retry(ctx, message) {
  if (!ctx.signal.aborted) ctx.root.replaceChildren(ctx.empty(message, null,
    ctx.btn('Повторить', ctx.render, 'refresh'), 'gap'));
}
function list(ctx) {
  // A full day of continuous recording can contain thousands of segments.
  const body = ctx.el('div', {class:'scroll-list'});
  const more = ctx.btn('Показать ещё', append);
  let rows, draw, count;
  function append() {
    body.append(...rows.slice(count, count+40).map(draw));
    count += 40;
    more.hidden = count >= rows.length;
  }
  function display(items, builder, message) {
    body.replaceChildren();
    rows = items;
    draw = builder;
    count = 0;
    append();
    if (!rows.length) body.append(ctx.el('p',{},message));
    body.scrollTop = 0;
  }
  return {node:ctx.el('div', {class:'stack'}, body, more), display};
}
function timeline(ctx, files, events, [dayStart,dayEnd], onseek) {
  const {el, time, signal} = ctx;
  let from = dayStart, instant = from, duration = dayEnd-dayStart;
  const canvas = el('canvas', {class:'track', 'aria-hidden':'true'});
  const slider = el('input', {type:'range', class:'scrub', min:0, max:duration,
    'aria-label':'Время в архиве', step:1000, oninput:e => onseek(from + Number(e.target.value))});
  const cursor = el('span', {class:'cursor'});
  const track = el('div', {class:'track-box'}, canvas, slider, cursor);
  const position = value => Math.max(0, Math.min(1, (value-from) / duration));
  function paint() {
    const dpr = devicePixelRatio || 1;
    const w = canvas.clientWidth;
    canvas.width = Math.ceil(w*dpr);
    canvas.height = Math.ceil(70*dpr);
    const g = canvas.getContext('2d');
    g.scale(dpr,dpr);
    g.fillStyle = '#0c1015';
    g.fillRect(0,10,w,34);
    g.fillStyle = '#8ea0ac';
    g.font = '12px system-ui';
    const ticks = w < 480 ? 4 : w < 800 ? 6 : 12;
    for (let i=0; i<=ticks; i++) {
      const x = w*i/ticks;
      g.fillRect(x,42,1,6);
      g.textAlign = i === 0 ? 'left' : i === ticks ? 'right' : 'center';
      const label = time(from + duration*i/ticks);
      g.fillText(duration <= 600000 ? label : label.slice(0,5), x, 64);
    }
    function bar(item,y,height,color) {
      const until = item.end ?? Date.now();
      if (until <= from || item.start >= from + duration) return;
      const start = position(item.start), end = position(until);
      g.fillStyle = color;
      g.fillRect(w*start, y, Math.max(1/dpr, w*(end-start)),height);
    }
    files.forEach(f => bar(f,17,20,'#43cab1'));
    for (const e of events) {
      if (e.kind === 'motion') bar(e,6,6,'#f5ba66');
      else if (['storage','stalled','auth','offline'].includes(e.kind))
        bar(e,38,5,e.kind === 'storage' ? '#f5809c' : '#ae8bed');
    }
  }
  const resize = new ResizeObserver(paint);
  resize.observe(canvas);
  signal.addEventListener('abort', () => resize.disconnect(), {once:true});
  const zoom = ctx.select('Масштаб шкалы', {day:'Сутки',hour:'Час',detail:'10 минут'},'day', center);
  function center() {
    duration = Math.min(dayEnd-dayStart, {day:dayEnd-dayStart, hour:3600000, detail:600000}[zoom.value]);
    from = Math.max(dayStart, Math.min(instant - duration/2, dayEnd-duration));
    slider.max = duration;
    paint();
    cursor.style.left = (position(instant)*100) + '%';
    slider.value = instant-from;
  }
  function move(at) {
    instant = at;
    if (at < from || at > from + duration) center();
    cursor.style.left = (position(at)*100) + '%';
    slider.value = at-from;
    slider.setAttribute('aria-valuetext',time(at));
  }
  const legend = el('div', {class:'row wrap legend'},
    el('span', {class:'file-mark'}, 'Запись'),
    events.some(e => e.kind === 'motion') && el('span', {class:'motion-mark'}, 'Движение'),
    events.some(e => ['stalled','offline','auth'].includes(e.kind)) && el('span', {class:'lost-mark'}, 'Нет потока'),
    events.some(e => e.kind === 'storage') && el('span', {class:'error-mark'}, 'Ошибка записи'));
  return {node:el('div', {class:'day-chart'}, track, el('div', {class:'row wrap between'}, legend, zoom)), move};
}

function companion(ctx, layout, primary, bounds, at) {
  const {el, select, state, signal, request} = ctx;
  const others = state.cameras.filter(c => c.id !== state.camera);
  if (!others.length) return;
  const video = el('video', {playsinline:true, muted:true, 'aria-label':'Вторая камера'});
  video.muted = true;
  const note = el('div', {class:'screen-note'});
  const frame = el('div', {class:'screen'}, video, note);
  let files, file, token = 0;
  const menu = select('Синхронно с камерой', {'':'Одна камера', ...Object.fromEntries(others.map(c => [c.id,c.name]))}, '', async e => {
    const id = e.target.value;
    const seq = ++token;
    files = file = null;
    release(video);
    if (!id) { frame.remove(); return; }
    note.textContent = 'Загрузка…';
    layout.append(frame);
    try {
      const data = await request('archive' + query(id,bounds), {signal});
      if (seq !== token || signal.aborted) return;
      files = data;
      sync();
    } catch { if (seq === token) note.textContent = 'Не удалось загрузить записи'; }
  });
  function sync() {
    if (!files) return;
    const instant = at();
    if (!file || file.start > instant || file.end <= instant) {
      const next = files.find(v => v.start <= instant && v.end > instant);
      if (next !== file) {
        if (next) video.src = videoUrl(next.id);
        else release(video);
        file = next;
      }
    }
    if (!file) { note.textContent = 'Нет записи'; return; }
    if (video.error) { note.textContent = 'Воспроизведение недоступно'; return; }
    note.textContent = '';
    const seconds = (instant - file.start)/1000;
    if (Math.abs(video.currentTime-seconds) > 0.4) video.currentTime = seconds;
    video.playbackRate = primary.playbackRate;
    if (primary.paused || primary.ended) video.pause();
    else if (video.paused) video.play().catch(() => { note.textContent = 'Воспроизведение недоступно'; });
  }
  signal.addEventListener('abort', () => release(video), {once:true});
  for (const event of ['timeupdate','playing','pause','ratechange','seeked']) primary.addEventListener(event,sync,{signal});
  return {menu,sync};
}

// Some browsers accept HEVC in an MP4 container but cannot decode it. Start
// requesting individual frames only after the native player reports failure.
function frameReview(ctx, clock) {
  const {el, btn, request, signal, stamp} = ctx;
  const canvas = el('canvas', {hidden:true, 'aria-label':'Кадр из архива'});
  const time = el('output', {});
  const slider = el('input', {type:'range', min:0, step:1, 'aria-label':'Положение в ролике'});
  const back = btn('−0,5 с', () => move(offset-500));
  const next = btn('+0,5 с', () => move(offset+500));
  const node = el('div', {class:'review', hidden:true},
    el('small', {}, 'Браузер не воспроизводит ролик. Перемещайтесь по снимкам или скачайте оригинал MP4.'),
    slider, el('div', {class:'row between wrap'}, back, time, next));
  let file, offset, timer, active, deadline = 0;
  function cancel() {
    clearTimeout(timer);
    active?.abort();
    active = null;
  }
  function stop() {
    cancel();
    file = null;
    node.hidden = canvas.hidden = true;
  }
  function move(value) {
    if (!file) return;
    offset = Math.min(+slider.max, Math.max(0, Math.round(value)));
    slider.value = offset;
    back.disabled = !offset;
    next.disabled = offset === +slider.max;
    clock(file.start + offset);
    time.textContent = 'Загрузка…';
    canvas.hidden = true;
    cancel();
    // Debounce drag gestures and start no more than two decodes per second.
    if (!document.hidden && !signal.aborted)
      timer = setTimeout(load, Math.max(100, deadline - performance.now()));
  }
  async function load() {
    const controller = active = new AbortController();
    const path = 'video/' + encodeURIComponent(file.id) + '/snapshot?at=' + offset;
    deadline = performance.now() + 500;
    try {
      const shot = await request(path, {binary:true, signal:controller.signal});
      const image = await createImageBitmap(shot.blob);
      try {
        if (controller.signal.aborted) return;
        canvas.width = image.width;
        canvas.height = image.height;
        canvas.getContext('2d').drawImage(image,0,0);
        canvas.hidden = false;
        const actual = shot.time ?? (file.start + offset);
        clock(actual);
        time.textContent = stamp(actual) + '.' + String(actual % 1000).padStart(3,'0');
      } finally { image.close(); }
    } catch {
      if (!controller.signal.aborted) time.textContent = 'Кадр недоступен';
    } finally { if (active === controller) active = null; }
  }
  slider.oninput = () => move(+slider.value);
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) cancel();
    else if (file) move(offset);
  }, {signal});
  signal.addEventListener('abort',stop,{once:true});
  return {node, canvas, stop, show(clip,at) {
    file = clip;
    slider.max = Math.max(0, clip.end - clip.start - 1);
    node.hidden = false;
    move(at-clip.start);
  }};
}

function library(ctx, bounds, files, events) {
  const {root, el, signal, btn, action, select, check, state, time, post, toast, preference, navigate} = ctx;
  const video = el('video', {controls:true, playsinline:true, preload:'metadata','aria-label':ctx.current().name});
  const error = el('div', {class:'screen-note'});
  const review = frameReview(ctx, clock);
  const stage = el('div', {class:'playback'}, el('div', {class:'screen'},video,review.canvas,error));
  const now = el('strong', {class:'archive-time'});
  const note = el('span', {class:'transition', role:'status'});
  const range = el('small', {});
  let index, instant, selectedRow, previousIndex, nextIndex;
  const chart = timeline(ctx, files, events, bounds, seek);
  const second = companion(ctx, stage, video, bounds, () => instant);
  const speeds = {1:'1×', 2:'2×', 5:'5×', 10:'10×'};
  const speed = select('Скорость', speeds, state.prefs.speed || 1, e => {
    preference('speed',+e.target.value);
    video.playbackRate = state.prefs.speed;
  });
  const skip = check('Пропускать паузы',state.prefs.skip, e => preference('skip',e.target.checked));
  const prev = action('prev','Предыдущий ролик',() => open(previousIndex, true));
  const next = action('next','Следующий ролик',() => open(nextIndex, true));
  const protect = btn('',toggleProtection);
  const download = el('a', {class:'button square', download:true, 'aria-label':'Скачать ролик', title:'Скачать'},ctx.icon('download'));
  const player = el('section', {class:'player'}, stage, review.node,
    el('div', {class:'player-controls'},
      el('div', {class:'row tight'}, prev, now, next),
      el('div', {class:'row tight'}, speed, download, state.user.admin && protect)),
    el('div', {class:'row wrap between playback-options'}, skip, second?.menu),
    chart.node, el('div', {class:'row wrap between legend'}, range, note,
      btn('Обновить', ctx.render, 'refresh')));
  const clips = list(ctx);
  const motion = events.filter(e => e.kind === 'motion');
  const moved = new Set(files.filter(f => motion.some(e => f.start < (e.end || Date.now()) && f.end > e.start)));
  const filters = {all:'Все записи'};
  if (moved.size) filters.motion = 'Движение';
  if (files.some(f => f.protected)) filters.saved = 'Защищённые';
  const filter = select('Метки', filters, 'all', showClips);
  const roles = el('section', {class:'card clips stack'}, el('div', {class:'row wrap between'},
    el('h2', {}, 'Ролики'), filter), clips.node, btn('События', () => navigate('events'), 'events'));
  root.replaceChildren(el('div', {class:'library'},player,roles));

  function mark() {
    selectedRow?.removeAttribute('aria-current');
    selectedRow = clips.node.querySelector('[data-clip="' + index + '"]');
    selectedRow?.setAttribute('aria-current','true');
    const f = files[index];
    protect.replaceChildren(ctx.icon(f.protected ? 'unlock' : 'lock'), f.protected ? 'Снять защиту' : 'Защитить');
    protect.disabled = !f;
    const size = f.size < 100000 ? Math.ceil(f.size/1000) + ' КБ' : (f.size/1e6).toFixed(1) + ' МБ';
    range.textContent = rangeLabel(ctx,f) + ' · ' + size;
  }
  function showClips() {
    const visible = files.filter(f => filter.value === 'all' || (filter.value === 'saved' ? f.protected : moved.has(f)));
    clips.display(visible.slice().reverse(), f => {
      const i = files.indexOf(f);
      const row = btn(el('span', {}, rangeLabel(ctx,f),
        el('small',{}, Math.max(1,Math.round((f.end-f.start)/1000)) + ' с',
          moved.has(f) && ' · Движение', f.protected && ' · Защищён')),
        () => open(i,true), 'timeline', 'list-row');
      row.dataset.clip = i;
      return row;
    }, 'Записей с такой меткой нет');
    if (index != null) mark();
  }
  async function toggleProtection() {
    const f = files[index];
    protect.disabled = true;
    try {
      await post('video/' + encodeURIComponent(f.id) + '/protect', {protected:!f.protected});
      if (signal.aborted) return;
      f.protected = !f.protected;
      if (f.protected && !filter.querySelector('[value=saved]')) filter.append(el('option', {value:'saved'}, 'Защищённые'));
      showClips();
    } catch (e) { toast(e.message); }
    finally { protect.disabled = false; }
  }
  function clock(at) {
    instant = at;
    chart.move(at);
    now.textContent = time(at);
  }
  function arrows(back, forward) {
    previousIndex = back;
    nextIndex = forward;
    prev.disabled = !files[back];
    next.disabled = !files[forward];
  }
  function open(i, play, at = files[i].start) {
    const f = files[i];
    note.textContent = '';
    error.textContent = '';
    arrows(i-1,i+1);
    if (index === i && video.hidden) { review.show(f, at); return; }
    if (index !== i) {
      review.stop();
      speed.hidden = video.hidden = false;
      if (second) second.menu.disabled = false;
      index = i;
      download.href = video.src = videoUrl(f.id);
      video.defaultPlaybackRate = +speed.value;
      video.playbackRate = +speed.value;
      mark();
    }
    video.currentTime = (at - f.start)/1000;
    clock(at);
    second?.sync();
    if (play) video.play().catch(e => {
      if (!signal.aborted && i === index && !video.hidden && e.name !== 'AbortError') note.textContent = 'Нажмите кнопку воспроизведения';
    });
  }
  function seek(at) {
    const i = files.findIndex(f => f.start <= at && at < f.end);
    if (i !== -1) { open(i,true,at); return; }
    const later = files.findIndex(f => f.start > at);
    video.pause();
    if (state.prefs.skip && later !== -1) {
      open(later,true);
      note.textContent = 'Переход к ' + time(files[later].start);
    } else {
      review.stop();
      clock(at);
      error.textContent = 'Нет записи в ' + time(at);
      note.textContent = later < 0 ? 'Конец записей за день' : 'Следующая запись ' + time(files[later].start);
      arrows(later < 0 ? files.length - 1 : later-1, later);
      second?.sync();
    }
  }
  video.ontimeupdate = () => {
    if (!video.hidden && index != null && !error.textContent) clock(files[index].start + Math.round(video.currentTime*1000));
  };
  video.onplay = () => { error.textContent = ''; arrows(index-1,index+1); };
  video.onratechange = () => {
    if (Object.hasOwn(speeds,video.playbackRate)) speed.value = video.playbackRate;
  };
  video.onerror = () => {
    if (signal.aborted || video.hidden || !video.error) return;
    if (![3,4].includes(video.error.code)) {
      error.textContent = 'Не удалось открыть ролик';
      ctx.refresh();
      return;
    }
    const clip = files[index];
    video.hidden = speed.hidden = true;
    release(video);
    if (second) {
      second.menu.value = '';
      second.menu.dispatchEvent(new Event('change'));
      second.menu.disabled = true;
    }
    note.textContent = '';
    if (instant >= clip.start && instant < clip.end) review.show(clip,instant);
  };
  video.onended = () => {
    const n = index + 1;
    if (!files[n]) return;
    const gap = files[n].start - files[index].end > 250;
    if (gap && !state.prefs.skip) { note.textContent = 'Следующая запись ' + time(files[n].start); return; }
    open(n,true);
    if (gap) note.textContent = 'Переход к ' + time(files[n].start);
  };
  signal.addEventListener('abort', () => release(video), {once:true});
  showClips();
  open(files.length-1, false);
  if (state.at != null) {
    const event = events.find(e => e.start === state.at && e.video);
    const i = files.findIndex(f => f.id === event?.video);
    if (i >= 0) open(i, true, Math.max(event.start, files[i].start));
    else seek(state.at);
  }
}

export function archiveView(ctx) {
  const {root, interval, state, el, signal, request, empty, btn} = ctx;
  const bounds = interval(), params = query(state.camera,bounds);
  root.append(el('p',{},'Загрузка записей…'));
  async function load() {
    try {
      const [files, events] = await Promise.all([
        request('archive' + params,{signal}), request('events' + params,{signal}).catch(() => null),
      ]);
      if (signal.aborted) return;
      if (!files.length) {
        root.replaceChildren(empty('За этот день нет записей', null, btn('Обновить',ctx.render,'refresh'), 'archive'));
        return;
      }
      library(ctx,bounds,files.sort((a,b) => a.start-b.start),events || []);
      if (!events) root.prepend(el('p',{class:'warning'},'Не удалось загрузить метки событий'));
    } catch { retry(ctx,'Не удалось загрузить архив'); }
  }
  load();
}

export function activityView(ctx) {
  const {root, interval, state, el, signal, request, empty, btn, eventNames, select, navigate} = ctx;
  const params = query(state.camera,interval());
  root.append(el('p',{},'Загрузка событий…'));
  async function load() {
    try {
      const data = await request('events' + params,{signal});
      if (signal.aborted) return;
      const events = data.sort((a,b) => b.start - a.start);
      if (!events.length) {
        root.replaceChildren(empty('За этот день нет событий', null, btn('Обновить',ctx.render,'refresh'), 'events'));
        return;
      }
      const types = Object.fromEntries([...new Set(events.map(e => e.kind))].map(kind => [kind,eventNames[kind] || 'Событие']));
      const filter = select('Тип события', {all:'Все события',...types}, 'all', show);
      const results = list(ctx);
      function show() {
        const chosen = events.filter(e => filter.value === 'all' || e.kind === filter.value);
        if (state.at) chosen.sort((a,b) => (b.start === state.at) - (a.start === state.at));
        results.display(chosen, e => el('div', {class:'config-row event ' + (state.at === e.start ? 'highlight' : '')},
          el('div', {},el('strong',{},eventNames[e.kind] || 'Событие'), el('small',{},rangeLabel(ctx,e))),
          e.video ? btn('Открыть', () => navigate('archive', e.camera, e.start), 'archive') : el('small', {}, 'Нет записи')));
      }
      root.replaceChildren(el('section', {class:'card stack'},
        el('div', {class:'row wrap between'}, filter, btn('Обновить',ctx.render,'refresh')), results.node));
      show();
    } catch { retry(ctx,'Не удалось загрузить события'); }
  }
  load();
}
