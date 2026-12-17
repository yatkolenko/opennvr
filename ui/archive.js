import { fullscreen } from './live.js';

function query(camera, [from,to]) {
  return '?' + new URLSearchParams({camera, from, to});
}
function videoUrl(id) { return './api/video/' + encodeURIComponent(id); }
function clipName(ctx, camera, file) {
  const name = camera.name.replace(/[^\p{L}\p{N}_-]+/gu,'_').slice(0,40);
  return ['OpenNVR',name,ctx.day(file.start),ctx.time(file.start).replaceAll(':','-')].join('_')+'.mp4';
}

// Navigating to an MP4 can strand a Home Screen app in the system preview.
// Prepare just the selected file. The second tap keeps share() inside a
// fresh user gesture even when the recorder took a long time to respond.
function saveOnPhone(ctx, parent, camera, file) {
  const {el, action, btn, signal} = ctx;
  const controller = new AbortController();
  const title = 'Сохранить видео';
  const name = clipName(ctx,camera,file);
  const message = el('p',{role:'status'},'Загрузка ролика с регистратора…');
  const buttons = el('div',{class:'stack'});
  const close = () => dialog.close();
  const dialog = el('dialog',{'aria-label':title},
    el('div',{class:'row between'},el('h2',{},title),action('close','Закрыть',close)),
    el('div',{class:'stack'},el('div',{},el('strong',{},name),
      el('small',{},rangeLabel(ctx,file)+' · '+(file.size/1e6).toFixed(1)+' МБ')),
    message,buttons));
  signal.addEventListener('abort',close,{once:true});
  dialog.onclose = () => {
    controller.abort();
    signal.removeEventListener('abort',close);
    dialog.remove();
  };
  parent.append(dialog);
  dialog.showModal();
  function unavailable() {
    message.textContent = 'Устройство не поддерживает сохранение этого файла. Откройте ссылку на запись в другом браузере и войдите в OpenNVR.';
    const url = new URL('./',location.href);
    url.hash = 'archive?' + new URLSearchParams({camera:camera.id,day:ctx.day(file.start),at:file.start});
    const link = el('input',{readonly:true,value:url.href,'aria-label':'Ссылка на запись',onfocus:e=>e.target.select()});
    buttons.replaceChildren(link);
    if (navigator.clipboard?.writeText) buttons.append(btn('Скопировать ссылку',async () => {
      try { await navigator.clipboard.writeText(url.href); message.textContent = 'Ссылка скопирована. Для просмотра нужен вход в OpenNVR.'; }
      catch { link.select(); }
    }));
  }
  async function prepare() {
    buttons.replaceChildren();
    message.textContent = 'Загрузка ролика с регистратора…';
    try {
      const {blob} = await ctx.request('video/'+encodeURIComponent(file.id),
        {binary:true, signal:controller.signal, timeout:120000});
      if (!dialog.open || signal.aborted) return;
      if (blob.size !== file.size || blob.type !== 'video/mp4') throw new Error('Invalid video');
      const data = {files:[new File([blob],name,{type:'video/mp4',lastModified:file.start})]};
      if (navigator.canShare && !navigator.canShare(data)) return unavailable();
      const share = btn('Открыть меню сохранения',async () => {
        share.disabled = true;
        try {
          await navigator.share(data);
          close();
        } catch (e) {
          if (e.name !== 'AbortError') message.textContent = 'Не удалось открыть меню. Повторите попытку или закройте окно.';
        } finally { share.disabled = false; }
      },'download','primary');
      message.textContent = 'В меню выберите «Сохранить видео» или «Сохранить в Файлы».';
      buttons.append(share);
    } catch (e) {
      if (!dialog.open || signal.aborted) return;
      message.textContent = e.status === 404 ? 'Ролик больше недоступен.' : 'Не удалось загрузить ролик целиком.';
      if (e.status !== 404) buttons.append(btn('Повторить',prepare,'refresh'));
    }
  }
  if (typeof navigator.share === 'function') prepare();
  else unavailable();
}
function rangeLabel(ctx, item) {
  const label = at => ctx.day(at) === ctx.state.day ? ctx.time(at) : ctx.stamp(at);
  return label(item.start) + ' – ' + (item.end ? label(item.end) : 'сейчас');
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
const clamp = (n, low, high) => Math.max(low, Math.min(high, n));
const marks = {
  file:['Запись','#43cab1'], motion:['Движение','#f5ba66'],
  detector_fallback:['Сбой анализа','#ff9370'],
  offline:['Нет потока','#ae8bed'], storage:['Ошибка записи','#f5809c'],
  restart:['Перезапуск','#72baff'], clock:['Изменение времени','#dae0e5'],
};
function markKind(kind) {
  return ['stalled','auth'].includes(kind) ? 'offline' : kind;
}

// All tracks use the same [start,end) UTC window, including on 23/25 hour days.
function timeline(ctx, tracks, [start,end], seek, focus, span) {
  const {el, action, signal, time} = ctx;
  const day = end-start, minimum = Math.min(day, 10000);
  const row = 44, height = row*tracks.length;
  const labels = tracks.map(({camera}) => {
    const label = ctx.btn(camera.name, () => focus(camera.id), null, 'truncate');
    label.title = camera.name;
    return label;
  });
  const canvas = el('canvas', {class:'track', 'aria-hidden':'true'});
  const ruler = el('canvas', {class:'archive-ruler', 'aria-hidden':'true'});
  const slider = el('input', {type:'range', class:'scrub', min:0, step:1, 'aria-label':'Время в архиве'});
  const cursor = el('span', {class:'cursor'});
  const box = el('div', {class:'track-box'}, canvas, slider, cursor);
  box.style.height = height + 'px';
  const many = tracks.length > 1;
  const lanes = el('div', {class:'archive-lanes'}, many && el('div',{class:'lane-names'}, labels), box);
  const tip = el('output', {class:'seek-tip', hidden:true});
  const axis = el('div',{class:'archive-axis'}, ruler, tip);
  const overview = el('div',{class:'archive-scale' + (many ? ' many' : '')},axis,lanes);
  const presets = {day, hour:3600000, detail:600000, minute:60000};
  const zoom = ctx.select('Масштаб шкалы',
    {day:'Сутки',hour:'Час',detail:'10 минут',minute:'Минута',custom:''}, 'day',
    () => scale(presets[zoom.value], instant, .5, true));
  const custom = zoom.querySelector('[value=custom]');
  custom.disabled = true;
  const less = action('minus','Уменьшить масштаб', () => scale(duration*2,instant,.5,true));
  const more = action('add','Увеличить масштаб', () => scale(duration/2,instant,.5,true));
  const earlier = action('prev','Раньше', () => pan(-duration/2));
  const later = action('next','Позже', () => pan(duration/2));
  const center = ctx.btn('К курсору', () => scale(duration,instant,.5,true),null,'center-cursor');
  center.title = 'Показать место воспроизведения на шкале';
  const controls = el('div',{class:'row tight scale-tools'}, earlier,less,zoom,more,later);
  const used = new Set(['file']);
  tracks.forEach(t => t.events.forEach(e => used.add(markKind(e.kind))));
  const legend = el('div',{class:'row wrap legend'}, Object.entries(marks).filter(([id]) => used.has(id))
    .map(([, [text,color]]) => {
      const label = el('span',{},text);
      label.style.setProperty('--mark',color);
      return label;
    }));
  const node = el('div',{class:'day-chart archive-chart'},controls,overview,legend);
  let duration = clamp(span ?? day,minimum,day), from = start, instant = start;
  let animation = 0, draw = 0, following = true;
  const fraction = t => (t-from)/duration;
  function move(value,follow=false) {
    if (follow) following = true;
    instant = value;
    if (following && !animation && (instant < from || instant >= from+duration))
      setWindow(instant-duration/3,duration);
    cursor.hidden = instant < from || instant > from+duration;
    cursor.style.left = clamp(fraction(instant)*100,0,100) + '%';
    slider.value = Math.round(instant-from);
    slider.setAttribute('aria-valuetext',time(instant));
  }
  function context(c,w,h) {
    const dpr = Math.min(2,devicePixelRatio || 1);
    c.width = Math.ceil(w*dpr);
    c.height = Math.ceil(h*dpr);
    const g = c.getContext('2d');
    g.scale(dpr,dpr);
    return g;
  }
  function paint() {
    draw = 0;
    const w = box.clientWidth;
    if (!w) return;
    const g = context(canvas,w,height), r = context(ruler,w,36);
    r.font = '12px system-ui';
    r.fillStyle = '#b7c8d6';
    const spacing = duration <= 600000 ? 68 : 49;
    const step = [1,2,5,10,15,20,30,60,120,300,600,900,1200,1800,3600,7200,10800,14400,21600,43200,86400]
      .find(s => s*1000*w/duration >= spacing)*1000;
    function tick(x,at,align) {
      r.fillRect(x,27,1,7);
      r.textAlign = align;
      const text = time(at);
      r.fillText(duration<=600000 ? text : text.slice(0,5),x,20);
    }
    tick(0,from,'left');
    tick(w,from+duration,'right');
    for (let t=start+Math.ceil((from-start)/step)*step; t < from+duration; t+=step) {
      const x = fraction(t)*w;
      if (x >= spacing*1.25 && x <= w-spacing*1.25) tick(x,t,'center');
    }
    function bar(item,y,h,kind) {
      const until = item.end ?? Date.now();
      if (!marks[kind] || until < from || item.start >= from+duration) return;
      const x = clamp(fraction(item.start),0,1)*w;
      const width = clamp(fraction(until),0,1)*w - x;
      if (kind === 'file' && width <= 0) return;
      g.fillStyle = marks[kind][1];
      // A zero-duration outage is a point, never a fake video interval.
      g.fillRect(x,y,Math.max(kind === 'file' ? 1 : 3,width),h);
    }
    tracks.forEach((track,i) => {
      const top = i*row;
      g.fillStyle = '#0c1015';
      g.fillRect(0,top+1,w,row-2);
      for (const file of track.files) bar(file,top+13,17,'file');
      for (const e of track.events) {
        const kind = markKind(e.kind);
        const y = kind === 'motion' ? 4 : kind === 'detector_fallback' ? 24 :
          ['restart','clock'].includes(kind) ? 36 : 31;
        bar(e,top+y,kind === 'motion' ? 7 : 5,kind);
      }
    });
  }
  function repaint() {
    if (!draw) draw = requestAnimationFrame(paint);
  }
  function setWindow(left,size) {
    duration = size;
    from = clamp(left,start,end-duration);
    slider.max = Math.round(duration)-1;
    const preset = Object.keys(presets).find(k => presets[k] === duration);
    const unit = duration >= 3600000 ? 3600000 : duration >= 60000 ? 60000 : 1000;
    custom.textContent = Math.round(duration/unit*10)/10 + (unit === 3600000 ? ' ч' : unit === 60000 ? ' мин' : ' с');
    zoom.value = preset || 'custom';
    earlier.disabled = from <= start;
    later.disabled = from+duration >= end;
    more.disabled = duration <= minimum;
    less.disabled = duration >= day;
    move(instant);
    repaint();
  }
  function scale(size,at,ratio,smooth=false) {
    cancelAnimationFrame(animation);
    const target = clamp(size,minimum,day), left = clamp(at-target*ratio,start,end-target);
    following = false;
    const old = duration, origin = from, began = performance.now();
    function frame(stamp) {
      const p = smooth && !matchMedia('(prefers-reduced-motion: reduce)').matches ?
        clamp((stamp-began)/180,0,1) : 1;
      const amount = 1 - (1-p)**3;
      animation = p < 1 ? requestAnimationFrame(frame) : 0;
      if (p === 1) {
        setWindow(left,target);
        following = instant >= from && instant < from+duration;
      } else setWindow(origin+(left-origin)*amount,old+(target-old)*amount);
    }
    frame(began);
  }
  function pan(offset) { scale(duration,from+offset,0,true); }
  function commit(value) {
    following = true;
    seek(clamp(Math.round(value),start,end-1));
  }
  slider.oninput = () => commit(from+Number(slider.value));
  slider.onkeydown = e => {
    const by = {ArrowLeft:-1000,ArrowRight:1000,ArrowDown:-1000,ArrowUp:1000,
      PageDown:-duration/4,PageUp:duration/4}[e.key];
    if (by != null) { e.preventDefault(); commit(instant+by); }
  };
  const points = new Map();
  let gesture;
  function location(e) {
    const rect = box.getBoundingClientRect();
    return clamp((e.clientX-rect.left)/rect.width,0,1);
  }
  function drag(e) {
    if (!points.has(e.pointerId)) return;
    points.set(e.pointerId,location(e));
    const [a,b] = points.values();
    if (points.size === 2) {
      scale(gesture.span*gesture.distance/Math.max(.001,Math.abs(a-b)),gesture.anchor,(a+b)/2);
    } else if (gesture.pan) scale(duration,gesture.anchor,a);
    else {
      tip.hidden = false;
      tip.textContent = time(Math.min(end-1,from+a*duration));
      tip.style.left = clamp(a*100,20,80) + '%';
    }
  }
  function finish(e) {
    if (!points.has(e.pointerId)) return;
    if (e.type === 'pointerup' && points.size === 1 && !gesture.pan) commit(from+location(e)*duration);
    points.delete(e.pointerId);
    tip.hidden = true;
    if (points.size) gesture = {pan:true,anchor:from+[...points.values()][0]*duration};
  }
  for (const target of [box,ruler]) {
    target.onpointerdown = e => {
      if (e.button !== 0 || points.size >= 2) return;
      e.preventDefault();
      cancelAnimationFrame(animation);
      animation = 0;
      target.setPointerCapture(e.pointerId);
      points.set(e.pointerId,location(e));
      const [a,b] = points.values();
      if (points.size === 2) {
        tip.hidden = true;
        gesture = {span:duration, distance:Math.abs(a-b), anchor:from+(a+b)*duration/2};
      } else gesture = {pan:target === ruler,anchor:from+a*duration};
      drag(e);
    };
    target.onpointermove = drag;
    target.onlostpointercapture = target.onpointercancel = target.onpointerup = finish;
    target.addEventListener('wheel', e => {
      e.preventDefault();
      const f = location(e);
      if (Math.abs(e.deltaX) > Math.abs(e.deltaY)) scale(duration,from+e.deltaX*duration/box.clientWidth,0);
      else scale(duration*Math.exp(clamp(e.deltaY*(e.deltaMode ? .035 : .0025),-1,1)),from+f*duration,f);
    }, {passive:false,signal});
  }
  const resize = new ResizeObserver(repaint);
  resize.observe(box);
  signal.addEventListener('abort', () => {
    resize.disconnect();
    cancelAnimationFrame(draw);
    cancelAnimationFrame(animation);
  }, {once:true});
  setWindow(start,duration);
  return {node, center, move, span:() => duration, select(id) {
    labels.forEach((label,i) => label.setAttribute('aria-pressed',String(tracks[i].camera.id === id)));
  }};
}

// The NAS admits one archive preview decode at a time. Coalesce pending
// requests by tile and keep one fair, rate-limited queue for the entire grid.
function previews(ctx) {
  const waiting = new Map();
  let active, timer, deadline = 0;
  function schedule() {
    if (active || timer || !waiting.size || ctx.signal.aborted || document.hidden) return;
    timer = setTimeout(load, Math.max(80, deadline-performance.now()));
  }
  async function load() {
    timer = null;
    if (ctx.signal.aborted || document.hidden || !waiting.size) return;
    const [key,job] = waiting.entries().next().value;
    waiting.delete(key);
    const controller = new AbortController();
    active = {key,controller};
    deadline = performance.now()+500;
    try {
      const shot = await ctx.request('video/'+encodeURIComponent(job.file.id)+'/snapshot?at='+job.offset,
        {binary:true,signal:controller.signal});
      if (controller.signal.aborted) return;
      const image = await createImageBitmap(shot.blob);
      try {
        if (!controller.signal.aborted) job.done(image,shot.time);
      } finally { image.close(); }
    } catch { if (!controller.signal.aborted) job.done(null); }
    finally { active = null; schedule(); }
  }
  ctx.signal.addEventListener('abort', () => {
    clearTimeout(timer);
    waiting.clear();
    active?.controller.abort();
  }, {once:true});
  return {
    add(key,job) { waiting.set(key,job); schedule(); },
    cancel(key) {
      waiting.delete(key);
      if (active?.key === key) active.controller.abort();
    },
  };
}

// A simultaneous seek in a large grid can exhaust the recorder's storage
// slots. Admit new MP4 opens in small batches until metadata is available.
function mediaQueue(signal) {
  const pending = new Map(), active = new Map();
  function drain() {
    if (signal.aborted || document.hidden) return;
    while (active.size < 3 && pending.size) {
      const [video,url] = pending.entries().next().value;
      pending.delete(video);
      const finish = () => {
        clearTimeout(timer);
        video.removeEventListener('loadedmetadata',finish);
        video.removeEventListener('error',finish);
        active.delete(video);
        drain();
      };
      const timer = setTimeout(finish,8000);
      video.addEventListener('loadedmetadata',finish);
      video.addEventListener('error',finish);
      active.set(video,finish);
      video.src = url;
    }
  }
  return {
    open(video,url) { pending.set(video,url); drain(); },
    cancel(video) { pending.delete(video); active.get(video)?.(); },
  };
}

function tile(ctx, track, queue, media, multiple, select, fallback) {
  const {el,signal} = ctx;
  const {camera} = track;
  const video = el('video', {playsinline:true, muted:true, preload:'auto', 'aria-label':camera.name});
  video.muted = true;
  const image = el('canvas', {hidden:true, 'aria-label':'Кадр из архива'});
  const badge = el('span',{class:'shot-time',hidden:true});
  const message = el('span',{class:'screen-note'});
  const frame = el('div',{class:'screen'}, video,image,badge,message);
  const title = el('span',{class:'archive-caption truncate'},camera.name);
  const node = ctx.btn([frame,multiple && title], () => select(camera.id), null, 'archive-tile');
  node.setAttribute('aria-label',camera.name);
  let clip, snapshot = false, error = false, target = 0, pending, lastOffset, rate;
  let stepping = false, nextStep = 0, manualOpen, previewReady;
  function clearImage() {
    queue.cancel(camera.id);
    lastOffset = null;
    image.hidden = badge.hidden = true;
  }
  function stop() {
    clearImage();
    media.cancel(video);
    if (video.hasAttribute('src')) release(video);
    video.hidden = true;
    clip = pending = null;
    snapshot = error = false;
    rate = null;
    stepping = false;
  }
  function shot(force) {
    const offset = Math.floor(target - clip.start);
    if (force) clearImage();
    if (lastOffset != null && Math.abs(lastOffset-offset)<500) return;
    lastOffset = offset;
    if (image.hidden) message.textContent = 'Загрузка кадра…';
    queue.add(camera.id,{file:clip,offset,done(bitmap,actual) {
      previewReady = true;
      if (!bitmap) {
        image.hidden = badge.hidden = true;
        message.textContent = 'Кадр недоступен';
        return;
      }
      image.width = bitmap.width;
      image.height = bitmap.height;
      image.getContext('2d').drawImage(bitmap,0,0);
      image.hidden = badge.hidden = false;
      badge.textContent = actual == null ? 'Снимок' : 'Снимок · '+ctx.time(actual)+'.'+String(actual%1000).padStart(3,'0');
      message.textContent = '';
    }});
  }
  function position() {
    if (!clip || snapshot || error) return;
    video.currentTime = (target-clip.start)/1000;
    nextStep = performance.now() + (multiple ? 320 : 125);
  }
  function reveal() {
    if (!clip || snapshot || error || video.seeking || video.readyState < 2) return;
    video.hidden = false;
    message.textContent = '';
    if (stepping) {
      badge.hidden = false;
      badge.textContent = 'Кадр · '+ctx.time(clip.start + video.currentTime*1000);
    }
  }
  // Browsers may reject a rate, silently clamp it, or reject play() later.
  // Keep the UTC clock at the requested speed and sample the local MP4
  // without queueing seeks or asking the NAS to transcode the stream.
  function setRate(speed) {
    rate = speed;
    badge.hidden = true;
    try {
      video.defaultPlaybackRate = speed;
      video.playbackRate = speed;
      stepping = video.playbackRate !== speed;
    } catch { stepping = true; }
    if (stepping) {
      video.pause();
      nextStep = 0;
    }
  }
  video.onloadedmetadata = position;
  video.onseeked = video.oncanplay = reveal;
  video.onerror = () => {
    if (!clip || !video.error || signal.aborted) return;
    video.hidden = true;
    if (![3,4].includes(video.error.code)) {
      error = true;
      message.textContent = 'Не удалось открыть ролик';
      ctx.refresh();
      return;
    }
    snapshot = true;
    release(video);
    if (manualOpen) fallback();
    shot(true);
  };
  function sync(file,instant,playing,speed,force) {
    target = instant;
    if (!file) {
      if (clip) stop();
      video.hidden = true;
      message.textContent = track.failed ? 'Ошибка загрузки архива' : 'Нет записи';
      return;
    }
    if (file !== clip) {
      stop();
      clip = file;
      manualOpen = force;
      previewReady = false;
      message.textContent = 'Загрузка…';
      media.open(video,videoUrl(file.id));
      setRate(speed);
    }
    if (snapshot) { shot(force); return; }
    if (error || !video.hasAttribute('src')) return;
    if (rate !== speed) setRate(speed);
    const drift = Math.abs(video.currentTime-(target-clip.start)/1000);
    const correct = stepping ? playing && performance.now() >= nextStep : drift > Math.max(.25,speed*.08);
    if (video.readyState >= 1 && (force || (!video.seeking && correct))) {
      if (force || !stepping) video.hidden = true;
      position();
    }
    if (!playing || stepping) {
      if (!video.paused) video.pause();
    } else if (video.paused && !pending && !video.ended) {
      const result = pending = video.play();
      result.catch(e => {
        if (result !== pending || signal.aborted || e.name === 'AbortError' || snapshot) return;
        if (e.name === 'NotSupportedError' && rate === speed && speed > 1) {
          stepping = true;
          video.pause();
          nextStep = 0;
        } else if (e.name === 'NotAllowedError') {
          error = true;
          message.textContent = 'Браузер заблокировал видео';
        }
      }).finally(() => { if (pending === result) pending = null; });
    }
  }
  signal.addEventListener('abort',stop,{once:true});
  // Give even a short clip a chance to show its first frame at high rates.
  // Later stepped seeks should not stop the playback clock.
  function ready() {
    if (snapshot) return previewReady;
    return !clip || error || video.readyState >= 2 || (stepping && !video.hidden);
  }
  return {node, sync, stop, snapshot:() => snapshot, ready};
}

// Avoid scanning thousands of segments or events on each clock tick.
function afterStart(items, at) {
  let lo = 0, hi = items.length;
  while (lo < hi) {
    const i = (lo+hi) >> 1;
    if (items[i].start <= at) lo = i+1;
    else hi = i;
  }
  return lo;
}

function locate(files, at) {
  const i = afterStart(files,at)-1;
  return {file:files[i]?.end > at ? files[i] : null,index:i,next:files[i+1]};
}

function clipList(ctx, choose) {
  const {el,btn,signal} = ctx;
  const clips = list(ctx);
  const title = el('h2',{});
  const filter = ctx.select('Метки', {all:'Все записи'}, 'all', show);
  const node = el('section',{class:'card clips stack'},
    el('div',{class:'row wrap between'},title,filter),clips.node,
    btn('События', () => ctx.navigate('events'), 'events'));
  let current, track, selected;
  const tags = {motion:new Set(), detector_fallback:new Set()};
  function mark(file) {
    current = file;
    selected?.removeAttribute('aria-current');
    selected = file && clips.node.querySelector('[data-clip="'+file.id+'"]');
    selected?.setAttribute('aria-current','true');
  }
  function show() {
    const value = filter.value;
    const filters = {all:'Все записи'};
    for (const [kind,files] of Object.entries(tags)) if (files.size) filters[kind] = marks[kind][0];
    if (track.files.some(f => f.protected)) filters.saved = 'Защищённые';
    filter.replaceChildren(...Object.entries(filters).map(([v,name]) => el('option',{value:v},name)));
    filter.value = filters[value] ? value : 'all';
    const visible = track.files.filter(f => filter.value === 'all' ||
      (filter.value === 'saved' ? f.protected : tags[filter.value].has(f)));
    clips.display(visible.reverse(), f => {
      const row = btn(el('span',{},rangeLabel(ctx,f),
        el('small',{}, Math.max(1,Math.round((f.end-f.start)/1000)) + ' с',
          tags.motion.has(f) && ' · Движение',
          tags.detector_fallback.has(f) && ' · Запись при сбое анализа', f.protected && ' · Защищён')),
        () => choose(f), 'timeline', 'list-row');
      row.dataset.clip = f.id;
      if (current === f) {
        selected = row;
        row.setAttribute('aria-current','true');
      }
      return row;
    }, track.failed ? 'Не удалось загрузить архив' :
      track.files.length ? 'Записей с такой меткой нет' : 'За этот день нет записей');
  }
  function open(t,multiple) {
    track = t;
    title.textContent = multiple ? t.camera.name : 'Ролики';
    filter.value = 'all';
    for (const [kind,files] of Object.entries(tags)) {
      files.clear();
      const events = t.events.filter(e => e.kind === kind);
      let i = 0;
      for (const f of t.files) {
        while (i < events.length && (events[i].end ?? Infinity) <= f.start) i++;
        if (events[i]?.start < f.end) files.add(f);
      }
    }
    if (!signal.aborted) show();
  }
  return {node,open,mark,show};
}

// A local time may be absent or occur twice on a clock-change day.
// Test each offset in the selected zone, independent of the browser zone.
function instants(ctx,[start,end],value) {
  const local = text => {
    const [hour,minute,second=0] = text.split(':').map(Number);
    return ((hour*60+minute)*60+second)*1000;
  };
  const wanted = local(value);
  const matches = new Set();
  for (let t=start; t<end; t+=1800000) {
    const at = t + wanted - local(ctx.time(t));
    if (at >= start && at < end && local(ctx.time(at)) === wanted) matches.add(at);
  }
  return [...matches].sort((a,b) => a-b);
}

function library(ctx, tracks, bounds, previous, reload, singleSelection) {
  const {el, action, signal, state, time, preference} = ctx;
  const [start,end] = bounds;
  const multiple = tracks.length > 1;
  let active = tracks.find(t => t.camera.id === state.camera);
  const queue = previews(ctx), media = mediaQueue(signal);
  const saved = new Set();
  const clock = ctx.btn('',jump,null,'archive-time');
  clock.title = 'Перейти ко времени';
  const notice = el('span',{class:'transition',role:'status'});
  const range = el('small',{});
  const play = action('play','Воспроизвести', () => toggle(!playing),'transport');
  const prev = action('prev','Предыдущий ролик',() => open(before));
  const next = action('next','Следующий ролик',() => open(after));
  const prevMotion = action('prev-motion','Предыдущее движение',() => goToMotion(earlierMotion));
  const nextMotion = action('next-motion','Следующее движение',() => goToMotion(laterMotion));
  const chart = timeline(ctx,tracks,bounds,at => seek(at,playing), focus,previous?.span);
  const speeds = {1:'1×',2:'2×',5:'5×',10:'10×',16:'16×',20:'20×',30:'30×'};
  const speed = ctx.select('Скорость',speeds,speeds[state.prefs.speed] ? state.prefs.speed : 1, () => {
    preference('speed',+speed.value);
    paint();
  });
  // A last page with a single visible tile still belongs to the grid.
  const skipping = () => singleSelection && state.prefs.skip === true;
  const skip = ctx.btn('Пропускать паузы', () => {
    preference('skip',!skipping());
    skip.setAttribute('aria-pressed',String(skipping()));
    if (playing && skipping() && !current) toggle(true);
  },null,'archive-skip');
  skip.title = 'Переходить к следующему ролику без ожидания, сохраняя запись до и после движения';
  skip.setAttribute('aria-pressed',String(skipping()));
  const protect = ctx.btn('',toggleProtection);
  const mobileSave = ctx.appleMobile();
  const download = mobileSave ? ctx.btn('Сохранить MP4', () => {
    if (!current) return;
    toggle(false);
    saveOnPhone(ctx,player,active.camera,current);
  },'download') : el('a',{class:'button square',download:true,'aria-label':'Скачать ролик',title:'Скачать ролик MP4'},ctx.icon('download'));
  const clips = clipList(ctx,open);
  const review = el('div',{class:'review',hidden:true},
    el('small',{},'Браузер не воспроизводит ролик. Доступны снимки и оригинал MP4.'),
    el('div',{class:'row between wrap'},
      ctx.btn('−0,5 с', () => step(-500)), ctx.btn('+0,5 с', () => step(500))));
  const scrub = el('input',{type:'range',min:0,step:1,'aria-label':'Положение в ролике',
    oninput:() => seek(current.start+Number(scrub.value),playing)});
  tracks.forEach(t => {
    t.player = tile(ctx,t,queue,media,multiple,
      id => multiple ? focus(id) : toggle(!playing),
      () => {
        if (!multiple) toggle(false);
        review.hidden = !tracks.some(t => t.player.snapshot());
      });
  });
  const grid = el('div',{class:'archive-grid grid ' + (multiple ? tracks.length<=4 ? 'four' : 'all' : 'one')},
    tracks.map(t => t.player.node));
  const videos = el('div',{class:'archive-videos'},grid);
  const full = fullscreen(ctx,videos);
  const warning = tracks.some(t => t.failed || t.missingEvents) &&
    el('p',{class:'warning'}, 'Не все записи или метки загружены. Обновите архив.');
  const tools = el('div',{class:'archive-tools'},
    el('div',{class:'player-controls transport-bar'},
      el('div',{class:'row tight transport-steps'},
        el('div',{class:'row tight'},prev,play,next),
        el('div',{class:'row tight motion-steps'},prevMotion,clock,nextMotion)),
      el('div',{class:'row tight transport-mode'},speed,singleSelection && skip,full)),
    !multiple && scrub, review);
  videos.append(tools);
  const controls = el('div',{class:'archive-navigation'},chart.node,
    el('div',{class:'row wrap between playback-options'},chart.center,ctx.btn('Обновить',reload,'refresh')),
    el('div',{class:'row wrap between legend'},
      el('div',{class:'grow'},range,notice),
      el('div',{class:'row tight'},download,state.user.admin && protect)));
  const player = el('section',{class:'player archive-player'},videos,controls);
  const node = el('div',{class:'library'+(multiple ? ' multi-archive' : '')},player,clips.node);
  const available = tracks.filter(t => t.files.length);
  const last = Math.min(end, Math.max(...available.map(t => t.files.at(-1).end)))-1;
  const first = Math.max(start, Math.min(...available.map(t => t.files[0].start)));
  let current, before, after, playing = false, instant, timer, tickAt;
  let motions, earlierMotion, laterMotion, lastJump;
  let hideTimer;
  function showControls() {
    clearTimeout(hideTimer);
    tools.classList.remove('idle');
    if (playing && videos.classList.contains('is-full')) {
      hideTimer = setTimeout(() => tools.classList.add('idle'), 3000);
    }
  }
  for (const event of ['pointermove','pointerdown','keydown','focusin'])
    videos.addEventListener(event,showControls,{signal});
  signal.addEventListener('abort', () => clearTimeout(hideTimer), {once:true});
  function jump() {
    const resume = playing;
    toggle(false);
    const input = el('input',{type:'time',step:1,required:true,value:time(instant)});
    const warning = el('p',{class:'warning',role:'alert'});
    const choice = ctx.select('Повторяющееся время', {0:'Первое вхождение',1:'Второе вхождение'},0);
    choice.hidden = true;
    const go = el('button',{type:'submit',class:'primary'},'Перейти');
    const dialog = el('dialog',{'aria-label':clock.title},
      el('div',{class:'row between'},el('h2',{},clock.title),action('close','Закрыть',() => dialog.close())),
      el('form',{class:'stack',onsubmit:e => {
        e.preventDefault();
        const options = instants(ctx,bounds,input.value);
        if (!options.length) {
          warning.textContent = 'Такого времени в эти сутки нет из-за перевода часов.';
          return;
        }
        if (options.length > 1 && choice.hidden) {
          warning.textContent = 'В эти сутки часы перевели назад. Выберите время.';
          choice.hidden = false;
          choice.focus();
          return;
        }
        dialog.close('seek');
        seek(options[choice.hidden ? 0 : +choice.value],resume,false);
      }},ctx.field('Время записи',input),warning,choice,go));
    input.oninput = () => { choice.hidden = true; warning.textContent = ''; };
    dialog.onclose = () => {
      dialog.remove();
      if (dialog.returnValue !== 'seek' && !signal.aborted && resume) toggle(true);
    };
    videos.append(dialog);
    dialog.showModal();
  }
  function step(ms) {
    const at = !multiple && current ? clamp(instant+ms,current.start,current.end-1) : instant+ms;
    seek(at,false,false);
  }
  function mark() {
    clips.mark(current);
    if (!current) {
      download.removeAttribute('href');
      range.textContent = active.failed ? 'Ошибка загрузки архива' : 'Нет записи в выбранное время';
    } else {
      const f = current;
      if (!mobileSave) {
        download.href = videoUrl(f.id);
        download.download = clipName(ctx,active.camera,f);
      }
      protect.replaceChildren(ctx.icon(f.protected ? 'unlock' : 'lock'), f.protected ? 'Снять защиту' : 'Защитить');
      protect.title = f.protected ? 'Разрешить автоматическую очистку этого ролика' : 'Сохранить этот ролик при автоматической очистке архива';
      protect.disabled = saved.has(f);
      const size = f.size < 100000 ? Math.ceil(f.size/1000)+' КБ' : (f.size/1e6).toFixed(1)+' МБ';
      range.textContent = (multiple ? active.camera.name+' · ' : '') + rangeLabel(ctx,f)+' · '+size;
      scrub.max = f.end-f.start-1;
    }
    scrub.hidden = protect.hidden = download.hidden = !current;
  }
  async function toggleProtection() {
    const file = current;
    if (!file || saved.has(file)) return;
    saved.add(file);
    protect.disabled = true;
    try {
      await ctx.post('video/'+encodeURIComponent(file.id)+'/protect',{protected:!file.protected});
      if (signal.aborted) return;
      file.protected = !file.protected;
      if (active.files.includes(file)) clips.show();
    } catch (e) { if (!signal.aborted) ctx.toast(e.message); }
    finally {
      saved.delete(file);
      if (current === file && !signal.aborted) mark();
    }
  }
  function focus(id) {
    active = tracks.find(t => t.camera.id === id);
    motions = active.events.filter(e => e.kind === 'motion' && e.start >= start && e.start < end);
    lastJump = null;
    if (state.camera !== id) ctx.setArchiveCamera(id);
    for (const t of tracks) t.player.node.setAttribute('aria-pressed',String(t === active));
    chart.select(id);
    clips.open(active,multiple);
    current = undefined;
    if (instant != null) paint();
  }
  function paint(force=false) {
    if (signal.aborted) return;
    clock.textContent = time(instant);
    clock.dataset.time = instant;
    chart.move(instant,force);
    const index = afterStart(motions,instant);
    laterMotion = motions[index];
    earlierMotion = motions[index-1];
    // A second Back tap during playback must not replay the same start
    // just because the clock advanced a few ticks after the first tap.
    if (earlierMotion && (earlierMotion.start === instant ||
        (playing && earlierMotion.start === lastJump?.start && performance.now() < lastJump.until))) {
      earlierMotion = motions[afterStart(motions,earlierMotion.start-1)-1];
    }
    prevMotion.disabled = !earlierMotion;
    nextMotion.disabled = !laterMotion;
    for (const t of tracks) {
      const {file,index,next:later} = locate(t.files,instant);
      t.file = file;
      if (!document.hidden) t.player.sync(file,instant,playing,+speed.value,force);
      if (t !== active) continue;
      before = t.files[file ? index-1 : index];
      after = later;
      prev.disabled = !before;
      next.disabled = !after;
      if (file !== current) {
        current = file;
        mark();
      }
    }
    if (current && !multiple) scrub.value = instant-current.start;
    review.hidden = !tracks.some(t => t.player.snapshot());
  }
  function open(file) { seek(file.start,true,false); }
  function goToMotion(event) {
    // A marker can outlive its recording. Land on the marker even when
    // automatic gap skipping is on instead of jumping to an unrelated clip.
    const resume = playing && event.start < last && !!locate(active.files,event.start).file;
    seek(event.start,resume,false);
    if (resume) lastJump = {start:event.start,until:performance.now()+1500};
  }
  function seek(at,resume,allowSkip=true) {
    lastJump = null;
    notice.textContent = '';
    instant = clamp(Math.round(at),start,end-1);
    if (allowSkip) advance(instant);
    if (instant > last || !available.length) resume = false;
    toggle(resume,true);
  }
  function advance(to) {
    // Test the boundary of the current file before advancing. At 30× one
    // clock tick can cross both a gap and an entire short recording.
    if (skipping()) {
      const {file,next} = locate(active.files,instant);
      if (next && (!file || (to >= file.end && next.start >= file.end))) {
        to = next.start;
        if (!file || next.start > file.end) notice.textContent = 'Переход к '+time(to);
      }
    }
    instant = to;
  }
  function toggle(value,force=false) {
    clearTimeout(timer);
    if (playing && !value) force = true;
    playing = Boolean(value && available.length && !document.hidden);
    showControls();
    if (playing && instant >= last) {
      instant = first;
      notice.textContent = 'Переход к '+time(instant);
      force = true;
    }
    if (playing) advance(instant);
    const label = playing ? 'Пауза' : 'Воспроизвести';
    play.title = label;
    play.setAttribute('aria-label',label);
    play.replaceChildren(ctx.icon(playing ? 'pause' : 'play'));
    play.disabled = !available.length;
    paint(force);
    if (playing) {
      tickAt = performance.now();
      timer = setTimeout(tick,40);
    }
  }
  // No camera owns the clock. A stalled or unsupported secondary decoder
  // cannot drive the cursor backwards or hide a gap on another track.
  function tick() {
    if (!playing || document.hidden || signal.aborted) return;
    const now = performance.now();
    const present = tracks.filter(t => t.file);
    if (!present.length || present.some(t => t.player.ready())) {
      advance(instant+Math.round((now-tickAt)*Number(speed.value)));
      if (instant >= last) {
        instant = last;
        toggle(false,true);
        return;
      }
      paint();
    }
    tickAt = now;
    timer = setTimeout(tick,40);
  }
  let resume = false;
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) {
      resume = playing;
      toggle(false);
      for (const t of tracks) t.player.stop();
    } else toggle(resume,true);
  }, {signal});
  signal.addEventListener('abort', () => clearTimeout(timer),{once:true});
  focus(active.camera.id);
  const latest = active.files.at(-1) || available.map(t => t.files.at(-1)).sort((a,b) => b.start-a.start)[0];
  const at = previous?.at ?? state.at;
  const event = at != null && !previous && active.events.find(e => e.start === at && e.video);
  const linked = event && active.files.find(f => f.id === event.video);
  seek(at == null ? latest?.start ?? start : Math.max(at,linked?.start ?? start),
    previous?.playing ?? (at != null && (!!linked || !!locate(active.files,at).file)),false);
  return {node,warning,focus,position:() => ({at:available.length ? instant : null,playing,span:chart.span()})};
}

export function archiveView(ctx) {
  const {root,el,state,action,btn,signal,request,ordered} = ctx;
  const cameras = ordered(), bounds = ctx.interval(), pageSize = 9;
  // An event opens its own camera without changing the saved archive grid.
  const stored = state.at == null && state.prefs.archiveCameras;
  let selected = Array.isArray(stored) && stored.includes(state.camera) ?
    cameras.filter(c => stored.includes(c.id)) : [ctx.current()];
  let current, libraryView, worker, visible = [], position;
  const body = el('div',{});
  const summary = el('summary',{});
  const choices = cameras.map(c => ctx.check(c.name,false, () => {
    apply.disabled = !choices.some(label => label.firstChild.checked);
  }));
  const apply = btn('Применить',() => choose(cameras.filter((_,i) => choices[i].firstChild.checked)), 'check','primary');
  const picker = el('details',{class:'archive-picker'},summary,
    el('div',{class:'card'},el('div',{class:'archive-checks'},choices),
      el('div',{class:'row between wrap'},btn('Отмена', () => { picker.open = false; }),apply)));
  function syncChoices() {
    choices.forEach((label,i) => { label.firstChild.checked = selected.includes(cameras[i]); });
    apply.disabled = false;
  }
  picker.ontoggle = syncChoices;
  const modes = {one:[1,'Одна камера'],two:[2,'Две камеры'],four:[4,'Четыре камеры'],all:[Infinity,'Все камеры']};
  const buttons = Object.entries(modes).map(([id,[n,label]]) => {
    const button = action(id,label,() => {
      const first = cameras.findIndex(c => c.id === state.camera);
      choose(n === Infinity ? cameras : cameras.slice(first).concat(cameras.slice(0,first)).slice(0,n));
    });
    button.disabled = Number.isFinite(n) && n > cameras.length;
    return button;
  });
  const pager = el('div',{class:'row tight'});
  const bar = el('div',{class:'row wrap between archive-bar'},picker,el('div',{class:'row tight segmented'},buttons),pager);
  root.replaceChildren(cameras.length > 1 ? bar : el('div',{}),body);
  function choose(list) {
    if (!list.length) return;
    picker.open = false;
    selected = list;
    ctx.preference('archiveCameras',selected.map(c => c.id));
    if (!selected.some(c => c.id === state.camera)) ctx.setArchiveCamera(selected[0].id);
    load();
  }
  function selectCamera(id) {
    const camera = cameras.find(c => c.id === id);
    if (!camera) return;
    if (libraryView && visible.includes(camera)) libraryView.focus(id);
    else {
      ctx.setArchiveCamera(id);
      if (!selected.includes(camera)) choose([camera]);
      else load();
    }
  }
  async function load() {
    if (signal.aborted) return;
    if (libraryView) position = libraryView.position();
    worker?.abort();
    worker = new AbortController();
    const local = worker.signal;
    libraryView = null;
    current = selected.findIndex(c => c.id === state.camera);
    const offset = Math.floor(current/pageSize)*pageSize;
    visible = selected.slice(offset,offset+pageSize);
    summary.textContent = 'Камеры · '+selected.length+' из '+cameras.length;
    syncChoices();
    buttons.forEach((button,i) => {
      const n = Object.values(modes)[i][0];
      button.setAttribute('aria-pressed',String(selected.length === (n === Infinity ? cameras.length : n) &&
        (n === Infinity || selected.length < cameras.length)));
    });
    pager.hidden = selected.length <= pageSize;
    if (!pager.hidden) {
      const back = action('prev','Предыдущие камеры',() => selectCamera(selected[offset-pageSize].id));
      const next = action('next','Следующие камеры',() => selectCamera(selected[offset+pageSize].id));
      back.disabled = offset === 0;
      next.disabled = offset+pageSize >= selected.length;
      pager.replaceChildren(back,el('small',{},(offset+1)+'–'+(offset+visible.length)+' из '+selected.length),next);
    }
    body.replaceChildren(el('p',{},'Загрузка записей…'));
    // Keep requests below the shared storage limit. Only visible tiles hold
    // media resources, even on installations with dozens of cameras.
    const tracks = visible.map(camera => ({camera,files:[],events:[]}));
    let cursor = 0;
    async function read() {
      while (!local.aborted && cursor < tracks.length) {
        const t = tracks[cursor++];
        const params = query(t.camera.id,bounds);
        try {
          t.files = await request('archive'+params,{signal:local});
          if (local.aborted) return;
          try {
            t.events = await request('events'+params,{signal:local});
            t.events.sort((a,b) => a.start-b.start);
          }
          catch { t.missingEvents = true; }
        } catch { t.failed = true; }
      }
    }
    await Promise.all(Array.from({length:Math.min(3,tracks.length)},read));
    if (local.aborted) return;
    if (tracks.every(t => t.failed)) {
      body.replaceChildren(ctx.empty('Не удалось загрузить архив',null,btn('Повторить',load,'refresh'),'gap'));
      return;
    }
    libraryView = library({...ctx,signal:local},tracks,bounds,position,load,selected.length === 1);
    body.replaceChildren(libraryView.node);
    if (libraryView.warning) body.prepend(libraryView.warning);
  }
  signal.addEventListener('abort', () => worker?.abort(),{once:true});
  load();
  return {selectCamera};
}

export function activityView(ctx) {
  const {root, state, el, signal, request, btn, eventNames, select, navigate} = ctx;
  const all = state.eventsCamera === 'all', bounds = ctx.interval();
  const cameras = ctx.ordered().filter(c => all || c.id === state.eventsCamera);
  const names = new Map(cameras.map(c => [c.id,c.name]));
  const events = [], missing = [];
  root.append(el('p',{},'Загрузка событий…'));
  // Fetch only authorized camera IDs. Bound concurrency as in the archive,
  // but combine the entire day before paginating, including off-screen cameras.
  let cursor = 0;
  async function read() {
    while (!signal.aborted && cursor < cameras.length) {
      const camera = cameras[cursor++];
      try {
        const rows = await request('events'+query(camera.id,bounds),{signal});
        for (const e of rows) if (e.camera === camera.id) events.push(e);
      } catch { missing.push(camera.name); }
    }
  }
  Promise.all(Array.from({length:Math.min(3,cameras.length)},read)).then(() => {
    if (signal.aborted) return;
    if (missing.length === cameras.length) return retry(ctx,'Не удалось загрузить события');
    const target = e => state.camera === e.camera && state.at === e.start;
    events.sort((a,b) => target(b)-target(a) || b.start-a.start || b.id-a.id);
    const kinds = new Set(events.map(e => e.kind));
    // Keep an explicit filter when changing day or camera, even with no matches.
    if (state.eventType !== 'all') kinds.add(state.eventType);
    const types = Object.fromEntries([...kinds].map(kind => [kind,eventNames[kind] || 'Событие']));
    const filter = select('Тип события', {all:'Все события',...types}, state.eventType, show);
    const results = list(ctx);
    function show() {
      state.eventType = filter.value;
      const chosen = events.filter(e => filter.value === 'all' || e.kind === filter.value);
      results.display(chosen, e => el('div', {class:'config-row event' + (target(e) ? ' highlight' : '')},
        el('div', {},el('strong',{},eventNames[e.kind] || 'Событие'),
          all && el('small',{class:'event-camera'},names.get(e.camera)), el('small',{},rangeLabel(ctx,e))),
        e.video ? btn('Открыть', () => navigate('archive', e.camera, e.start), 'archive') : el('small', {}, 'Нет записи')),
      missing.length ? 'Среди загруженных событий совпадений нет' :
        filter.value === 'all' ? 'За этот день нет событий' : 'За этот день нет событий выбранного типа');
    }
    const help = el('details',{class:'event-help'},el('summary',{},'Что означают события'),
      el('div',{class:'stack'},
        el('p',{},el('b',{},'Нет связи. '),'Регистратор потерял видеопоток или не смог подключиться к камере.'),
        el('p',{},el('b',{},'Кадр застыл. '),'За 10 секунд регистратор не получил пригодных новых кадров или время кадров перестало меняться. Неподвижная сцена сама по себе не вызывает это событие.'),
        el('p',{},el('b',{},'Перезапуск. '),'От последнего сигнала активности или конца записи до первого кадра после запуска OpenNVR. Включает ожидание камеры, в том числе после обновления.')));
    root.replaceChildren(el('section', {class:'card stack'},
      el('div', {class:'row wrap between'}, filter, btn('Обновить',ctx.render,'refresh')),
      help, missing.length > 0 && el('p',{class:'warning',role:'alert'},
        'Не удалось загрузить события с камер — '+missing.join(', ')+'. Нажмите «Обновить», чтобы повторить.'),results.node));
    show();
  });
}
