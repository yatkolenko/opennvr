import { liveView, zoneEditor } from './live.js';
import { archiveView, activityView } from './archive.js';

// Nodes always receive camera names and other remote strings as text.
function el(tag, attrs, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(attrs || {})) {
    if (value == null || value === false) continue;
    if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
    else node.setAttribute(key, value === true ? '' : value);
  }
  node.append(...children.flat().filter(x => x != null && x !== false));
  return node;
}
function icon(name) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('class', 'glyph');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  const use = document.createElementNS(ns, 'use');
  use.setAttribute('href', '#' + name);
  svg.append(use);
  return svg;
}
function btn(label, onclick, symbol, cls = '') {
  return el('button', { type:'button', class:cls, onclick }, symbol && icon(symbol), label);
}
function action(symbol, label, onclick, cls = '') {
  const button = btn(null, onclick, symbol, 'square ' + cls);
  button.title = label;
  button.setAttribute('aria-label', label);
  return button;
}
function field(name, control, hint) {
  return el('label', { class:'field' }, name, control, hint && el('small', {}, hint));
}
function check(label, checked, onchange) {
  return el('label', { class:'check' }, el('input', {type:'checkbox', checked, onchange}), label);
}
function select(label, options, value, onchange) {
  const node = el('select', {'aria-label':label, onchange},
    Object.entries(options).map(([v, name]) => el('option', {value:v}, name)));
  node.value = value;
  return node;
}
function empty(title, detail, button, symbol = 'live') {
  return el('section', { class:'empty' }, icon(symbol), el('h2', {}, title),
    detail && el('p', {}, detail), button);
}
const byId = id => document.getElementById(id);
const app = byId('app');
const state = {
  user:null, csrf:null, cameras:[], camera:null, day:null, section:'live',
  eventsCamera:'all', eventType:'all',
  offline:false, prefs:{}, at:null,
};
const sections = {live:'Онлайн', archive:'Архив', events:'События', alerts:'Уведомления', system:'Система'};
const modes = { motion:'По движению', continuous:'Непрерывно', off:'Запись выключена' };
const statuses = {
  paused:'Подключение отключено', online:'В сети', connecting:'Подключение', offline:'Нет связи с камерой',
  auth:'Проверьте доступ к камере', stalled:'Кадр застыл', storage:'Ошибка записи',
};
const eventNames = {
  ...notificationLabels,
  detector_fallback:'Запись при сбое анализа движения',
  clock:'Изменение времени', restart:'Перезапуск',
};
let screen, session, view, toastId;
function toast(message) {
  const node = byId('toast');
  node.textContent = message;
  node.hidden = false;
  clearTimeout(toastId);
  toastId = setTimeout(() => { node.hidden = true; }, 4200);
}
function preferenceKey() { return 'opennvr:' + state.user.name; }
function save() {
  try { localStorage.setItem(preferenceKey(), JSON.stringify(state.prefs)); }
  catch { toast('Браузер не сохраняет настройки'); }
}
function preference(key, value) {
  state.prefs[key] = value;
  save();
}
function ordered() {
  const order = state.prefs.order || [];
  const rank = c => order.includes(c.id) ? order.indexOf(c.id) : order.length;
  return [...state.cameras].sort((a,b) => rank(a) - rank(b));
}
function current() { return state.cameras.find(c => c.id === state.camera); }
function connection(c) {
  if (!state.user.admin || state.offline || c.paused) return status(c);
  const reason = c.reason || c.detector_reason;
  if (!reason) {
    const main = c.codec && c.width && c.height && c.codec + ' ' + c.width + '×' + c.height;
    const detector = c.detector_codec && c.detector_size && 'Анализ ' + c.detector_codec + ' ' + c.detector_size.join('×');
    return [status(c), main, detector].filter(Boolean).join(' · ');
  }
  const hint = {
    codec_h265:'Формат H.265 этого потока недоступен в текущей сборке', no_video:'Нет видеодорожки', auth:'Отказ в доступе',
    tcp_connect:'Регистратор не смог установить TCP-соединение с камерой',
    tcp_refused:'Соединение отклонено', tcp_unreachable:'Адрес камеры недоступен с регистратора',
    tcp_network:'Сеть камеры недоступна с регистратора', tcp_timeout:'Истекло время подключения к камере',
    tcp_denied:'Система запретила подключение к камере', dns:'Не удалось определить IP-адрес камеры',
    waiting_key:'Ожидание ключевого кадра', missing_parameters:'Нет параметров видеопотока',
    h264_fmtp:'Нет параметров H.264', h265_fmtp:'Нет параметров H.265',
    h264_clock:'Частота RTP отличается от 90 кГц', h265_clock:'Частота RTP отличается от 90 кГц',
    describe_timeout:'Нет ответа RTSP', setup_timeout:'Камера не открыла сеанс',
    rtp_timeout:'Кадры не поступают', rtp_eof:'Камера закрыла соединение',
    storage:'Проверьте место на диске и квоту', lag:'Анализ не успевает за потоком',
    detector_timeout:'Нет новых кадров для анализа',
  }[reason];
  const detail = hint ? hint + ' (' + reason + ')' : reason;
  return status(c) + ' · ' + (c.reason ? detail : 'Детектор — ' + detail);
}
function status(c) {
  if (state.offline) return 'Сервер недоступен';
  if (c.status === 'online' && c.detector_fallback) {
    return c.detector_reason ? 'Детектор недоступен · непрерывный режим' : 'Детектор восстановлен · дозапись';
  }
  return statuses[c.status] || 'Нет данных';
}

// Format in the selected time zone. Convert each midnight independently for DST.
let zone, clock, calendar;
function setZone(tz) {
  zone = tz || Intl.DateTimeFormat().resolvedOptions().timeZone;
  clock = new Intl.DateTimeFormat('ru-RU', {timeZone:zone, hour:'2-digit', minute:'2-digit', second:'2-digit'});
  calendar = new Intl.DateTimeFormat('sv-SE', {timeZone:zone, year:'numeric', month:'2-digit', day:'2-digit'});
}
setZone();
function day(ms = Date.now()) { return calendar.format(ms); }
function time(ms) { return ms == null ? '—' : clock.format(ms); }
function stamp(ms) {
  if (ms == null) return '—';
  return (day(ms) === day() ? '' : day(ms).split('-').reverse().join('.') + ' ') + time(ms);
}
function shifted(date, delta) {
  return new Date(Date.parse(date + 'T00:00:00Z') + delta * 86400000).toISOString().slice(0,10);
}
function midnight(date) {
  // Use the first local instant of a date, even if a clock change skips 00:00.
  const utc = Date.parse(date + 'T00:00:00Z');
  let lo = utc - 86400000, hi = utc + 86400000;
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2);
    if (day(mid) < date) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}
function interval() {
  return [midnight(state.day), midnight(shifted(state.day, 1))];
}
function online(failed) {
  state.offline = failed;
  if (byId('network')) byId('network').hidden = !failed;
}

async function request(path, {body, binary, signal, pushDevice, timeout = 12000} = {}) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeout);
  const scope = session?.signal;
  const abort = () => controller.abort();
  signal?.addEventListener('abort', abort, {once:true});
  scope?.addEventListener('abort', abort, {once:true});
  if (signal?.aborted || scope?.aborted) abort();
  try {
    const opts = {cache:'no-store', signal:controller.signal, redirect:'error'};
    if (pushDevice) opts.headers = {'X-Push-Device':pushDevice};
    if (body != null) {
      opts.method = 'POST';
      opts.headers = {'Content-Type':'application/json'};
      if (state.csrf) opts.headers['X-CSRF'] = state.csrf;
      opts.body = JSON.stringify(body);
    }
    const response = await fetch('./api/' + path, opts);
    if (response.status === 401 && state.user) login(false, 'Сеанс истёк. Войдите снова.');
    if (!response.ok) {
      const error = new Error(({
        400:'Проверьте заполненные поля', 401:'Нужно войти в систему', 403:'Нет доступа',
        404:'Данные не найдены', 409:'Такая запись уже существует', 422:'Проверьте параметры',
        429:'Слишком много попыток. Попробуйте позже.',
      })[response.status] || 'Сервер не смог выполнить запрос');
      error.status = response.status;
      throw error;
    }
    if (binary) return {blob:await response.blob(), time:Number(response.headers.get('X-Time')) || null};
    return response.status === 204 ? {} : await response.json();
  } catch (e) {
    if (e.status || scope?.aborted || signal?.aborted) throw e;
    throw new Error('Нет ответа от сервера');
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener('abort', abort);
    scope?.removeEventListener('abort', abort);
  }
}
function post(path, body) { return request(path, {body}); }
function brand() {
  return el('div', {class:'brand'}, el('img', {src:'./icon.svg', alt:'', width:38, height:38}),
    el('span', {}, 'Open', el('b', {}, 'NVR')));
}
function input(type, attrs = {}) {
  return el('input', {type, ...attrs});
}
function nameInput() {
  return input('text', {required:true, maxlength:64, autocomplete:'username', name:'name'});
}
function passwordInput(fresh = true, name = 'password') {
  return input('password', {
    required:true, minlength:fresh ? 12 : null, maxlength:128, name,
    autocomplete:fresh ? 'new-password' : 'current-password',
  });
}
function formWithSubmit(label, submit, ...items) {
  const send = el('button', {type:'submit', class:'primary'}, label);
  const error = el('p', {class:'error', role:'alert'});
  const form = el('form', {class:'stack',method:'post'}, items, error, send);
  form.addEventListener('submit', async e => {
    e.preventDefault();
    if (send.disabled) return;
    error.textContent = '';
    send.disabled = true;
    try { await submit(); }
    catch (e) { error.textContent = e.message; }
    finally { send.disabled = false; }
  });
  return form;
}
function clearSession() {
  screen?.abort();
  session?.abort();
  session = null;
  clearTimeout(syncTimer);
  confirmedDevice = null;
  document.querySelectorAll('dialog').forEach(x => x.close());
  app.replaceChildren();
  byId('toast').hidden = true;
  Object.assign(state, {user:null, csrf:null, cameras:[], camera:null, prefs:{}, offline:false, day:null, at:null,
    eventsCamera:'all', eventType:'all'});
  view = null;
}
function login(setup, message) {
  clearSession();
  document.title = 'OpenNVR';
  const username = nameInput(), password = passwordInput(setup);
  const token = input('password', {required:true, maxlength:128, autocomplete:'one-time-code'});
  const remember = input('checkbox', {name:'remember'});
  const loginForm = formWithSubmit(setup ? 'Создать аккаунт' : 'Войти', async () => {
    const data = {name:username.value.trim(), password:password.value};
    if (setup) data.token = token.value.trim();
    else if (remember.checked) data.remember = true;
    try { await start(await post(setup ? 'setup' : 'login', data)); }
    catch (e) {
      if (e.status === 403) throw new Error(setup ? 'Проверьте код установки' : 'Проверьте имя и пароль');
      if (e.status === 503 && data.remember) throw new Error('Не удалось запомнить вход. Снимите флажок и войдите на 12 часов.');
      throw e;
    } finally { password.value = ''; }
  }, setup && field('Код установки', token), field('Имя пользователя', username),
  field('Пароль', password, setup ? 'От 12 до 128 символов' : null),
  !setup && el('label', {class:'check'}, remember, el('span', {}, 'Запомнить вход на 30 дней',
    el('small', {}, 'Только на личном устройстве'))));
  app.append(el('div', {class:'gate'}, el('main', {class:'card auth stack'},
    brand(), el('h1', {}, setup ? 'Создание владельца' : 'Вход в систему'),
    message && el('p', {role:'alert'}, message),
    !isSecureContext && el('p', {class:'warning'}, 'Соединение не защищено. Для входа используйте HTTPS.'),
    loginForm)));
  (setup ? token : username).focus();
}
async function logout() {
  try {
    await post('logout', {});
    history.replaceState(null, '', location.pathname);
    login(false);
  } catch (e) { toast(e.message); }
}

function navigate(section, camera = state.camera, at = null) {
  if (section === 'events') {
    if (at != null) {
      state.eventsCamera = camera;
      state.eventType = 'all';
    }
    if (!state.cameras.some(c => c.id === state.eventsCamera)) state.eventsCamera = 'all';
  }
  state.section = section;
  state.camera = camera;
  state.at = at;
  if (at != null) state.day = day(at);
  if (camera !== state.prefs.current) preference('current', camera);
  const hash = new URLSearchParams({day:state.day});
  if (section === 'events') hash.set('camera', state.eventsCamera);
  else if (camera) hash.set('camera', camera);
  if (at != null) hash.set('at', at);
  history.replaceState(null, '', '#' + section + '?' + hash);
  render();
}
// Switching the focused tile must not tear down the other archive players.
function setArchiveCamera(id) {
  if (state.section !== 'archive' || !state.cameras.some(c => c.id === id)) return;
  state.camera = id;
  state.at = null;
  if (id !== state.prefs.current) preference('current', id);
  byId('camera').value = id;
  history.replaceState(null, '', '#archive?' + new URLSearchParams({day:state.day, camera:id}));
}
function chooseCamera(event) {
  const id = event.target.value;
  if (state.section === 'events') {
    state.eventsCamera = id;
    navigate('events', id === 'all' ? state.camera : id);
  } else if (state.section === 'archive' && view?.selectCamera) view.selectCamera(id);
  else navigate(state.section, id);
}
function followLink() {
  const [section, params] = location.hash.slice(1).split('?');
  const query = new URLSearchParams(params);
  const date = query.get('day'), at = Number(query.get('at'));
  state.day = /^\d{4}-\d{2}-\d{2}$/.test(date) && Number.isFinite(Date.parse(date)) ? date : day();
  const linked = state.cameras.find(c => c.id === query.get('camera'))?.id;
  if (section === 'events') state.eventsCamera = linked || 'all';
  const camera = linked || state.camera;
  navigate(Object.hasOwn(sections, section) ? section : 'live', camera, at > 0 && at < 1e14 ? at : null);
}
function updateCameraSelect() {
  const select = byId('camera');
  if (!select) return;
  select.replaceChildren(...ordered().map(c => el('option', {value:c.id}, c.name)));
  if (!state.cameras.length) select.append(el('option', {value:''}, 'Нет камер'));
  else if (state.section === 'events') select.prepend(el('option', {value:'all'}, 'Все камеры'));
  select.disabled = !state.cameras.length;
  select.value = state.section === 'events' && state.cameras.length ? state.eventsCamera : state.camera || '';
}
function setDay(value) {
  if (!value || value < '1970-01-02' || value > '9999-12-30') { byId('date').value = state.day; return; }
  state.day = value;
  navigate(state.section);
}
function shell() {
  const nav = el('nav', {'aria-label':'Разделы'}, Object.entries(sections).map(([id, label]) => {
    const tab = btn(el('span', {}, label), () => navigate(id), id, 'tab');
    tab.id = 'tab-' + id;
    return tab;
  }));
  const camera = el('select', {id:'camera', 'aria-label':'Камера', onchange:chooseCamera});
  const date = input('date', {id:'date', min:'1970-01-02', max:'9999-12-30', 'aria-label':'Дата', onchange:e => setDay(e.target.value)});
  app.replaceChildren(el('div', {class:'shell'},
    el('aside', {}, brand(), nav,
      el('div', {class:'account'}, el('span', {class:'truncate'}, state.user.name), action('exit', 'Выйти', logout))),
    el('main', {class:'content'},
      el('header', {}, el('h1', {id:'page-title'}), camera,
        el('div', {class:'datebar'}, action('prev', 'Предыдущий день', () => setDay(shifted(state.day,-1))),
          date, action('next', 'Следующий день', () => setDay(shifted(state.day,1))))),
      el('div', {class:'warning row', id:'network', role:'alert', hidden:true},
        icon('gap'), 'Нет связи с сервером', btn('Повторить', refresh)),
      el('div', {id:'view'}))));
}
function render() {
  if (!state.user || !byId('view')) return;
  screen?.abort();
  screen = new AbortController();
  const section = state.section, root = byId('view');
  root.replaceChildren();
  document.title = sections[section] + ' · OpenNVR';
  for (const id of Object.keys(sections)) {
    const tab = byId('tab-' + id);
    if (id === section) tab.setAttribute('aria-current', 'page');
    else tab.removeAttribute('aria-current');
  }
  byId('page-title').textContent = sections[section];
  updateCameraSelect();
  byId('date').value = state.day;
  const ctx = {
    root, signal:screen.signal, state, el, btn, action, field, check, select, empty, icon,
    request, post, toast, preference, current, ordered, navigate, render, interval, setArchiveCamera,
    time, stamp, day, status, modes, eventNames, cameraEditor, refresh, appleMobile,
  };
  if (!current() && !['system','alerts'].includes(section)) {
    root.append(empty('Нет камер', state.user.admin ? 'Подключите камеру с потоком RTSP.' : 'Обратитесь к владельцу для доступа к камерам.',
      state.user.admin && btn('Добавить камеру', () => cameraEditor(), 'add', 'primary')));
    view = null;
    return;
  }
  view = ({live:liveView, archive:archiveView, events:activityView, alerts:alertsView, system:systemView})[section](ctx);
}
function modal(title) {
  const box = el('dialog', {'aria-label':title});
  const controller = new AbortController();
  const close = () => box.close();
  box.addEventListener('close', () => { controller.abort(); box.remove(); }, {once:true});
  box.append(el('div', {class:'row between'}, el('h2', {}, title), action('close', 'Закрыть', close)));
  document.body.append(box);
  box.showModal();
  return {box, close, signal:controller.signal};
}
function numeric(value, min, max) {
  return input('number', {value, min, max, required:true});
}
function sizeMB(n) {
  if (!Number.isFinite(n)) return '—';
  if (n > 0 && n < 0.01) return 'меньше 0,01 МБ';
  return n.toLocaleString('ru-RU', {maximumFractionDigits:2}) + ' МБ';
}
function cameraById(id) { return state.cameras.find(x => x.id === id); }
function cameraUsage(c) {
  return 'Занято ' + sizeMB(c.used_mb) + (c.quota_mb ? ' из ' + sizeMB(c.quota_mb) : ' · общий лимит');
}
// Camera credentials and the owner's login share the same origin. Keep the
// credential fields out of the DOM until the owner opts in to changing them.
const cameraField = {
  autocomplete:'off', autocapitalize:'none', spellcheck:'false',
  'data-1p-ignore':'true', 'data-lpignore':'true', 'data-bwignore':'true',
};
function cameraCredentials(existing, signal) {
  const section = el('div', {class:'pair', hidden:true});
  const options = existing ? {keep:'Оставить как есть', edit:'Указать логин и пароль', clear:'Подключаться без пароля'}
    : {keep:'Без пароля', edit:'Указать логин и пароль'};
  const access = select('Доступ к камере', options, 'keep', renderFields);
  let name, password;
  function reset() {
    if (name) name.value = password.value = '';
    name = password = null;
    section.replaceChildren();
    section.hidden = true;
  }
  signal.addEventListener('abort', reset, {once:true});
  function renderFields() {
    reset();
    if (access.value !== 'edit') return;
    name = input('text', cameraField);
    password = input('password', {...cameraField, autocomplete:'new-password', readonly:true});
    password.onfocus = () => { password.readOnly = false; };
    section.append(field('Логин камеры', name), field('Пароль камеры', password));
    section.hidden = false;
  }
  function apply(data) {
    if (access.value === 'clear') data.username = data.password = '';
    if (access.value !== 'edit') return;
    if (CSS.supports('selector(:autofill)') && (name.matches(':autofill') || password.matches(':autofill'))) {
      renderFields();
      throw new Error('Введите данные камеры вручную. Автозаполнение отключено.');
    }
    if (!name.value && !password.value) throw new Error('Укажите данные для входа в камеру.');
    if (name.value) data.username = name.value;
    if (password.value) data.password = password.value;
  }
  return {access:field('Доступ к камере', access), section, apply,
    cancel() { access.value = 'keep'; reset(); }};
}

const cameraUpdates = new EventTarget();
function cameraConnection(camera, signal) {
  const existing = Boolean(camera);
  const options = {...cameraField, placeholder:existing ? 'Оставить текущий адрес' : 'Полный адрес RTSP'};
  const url = input('url', {...options, required:!existing});
  const sub = input('url', options);
  const credentials = cameraCredentials(existing,signal);
  const clearSub = check('Отключить второй поток', false, e => { sub.disabled = e.target.checked; });
  const editor = el('div', {class:'stack connection-fields', hidden:existing},
    field('Основной поток RTSP', url), field('Второй поток для анализа', sub),
    existing && clearSub, credentials.access, credentials.section,
    el('small', {}, existing ? 'Заполните только те поля, которые хотите заменить. Укажите полный адрес RTSP без логина и пароля.' :
      'Укажите адрес RTSP без логина и пароля. Если второй поток не задан, для анализа используется основной.'));
  const heading = el('div', {class:'row between wrap'}, el('strong', {}, 'Подключение'));
  const root = el('section', {class:'camera-connection'}, heading, editor);
  if (existing) {
    const summary = el('div', {class:'connection-summary'});
    const stateLabel = el('span', {class:'connection-state'});
    const mainFormat = el('small'), secondaryFormat = el('small');
    function update() {
      const current = cameraById(camera.id) || camera;
      stateLabel.textContent = status(current) +
        (!state.offline && current.last_frame && current.status === 'online' ? ' · кадр ' + time(current.last_frame) : '');
      stateLabel.classList.toggle('connected', !state.offline && current.status === 'online' && !current.detector_fallback);
      const format = (codec, width, height) =>
        [codec, width && height && width+' × '+height].filter(Boolean).join(' · ');
      mainFormat.textContent = format(current.codec, current.width, current.height);
      secondaryFormat.textContent = format(current.detector_codec, ...(current.detector_size || []));
    }
    heading.append(stateLabel);
    root.append(summary);
    update();
    cameraUpdates.addEventListener('change', update, {signal});
    const change = btn('Изменить подключение', () => {
      summary.hidden = true;
      editor.hidden = false;
      url.focus({preventScroll:true});
    }, 'edit');
    editor.append(btn('Отменить изменения подключения', () => {
      url.value = sub.value = '';
      clearSub.querySelector('input').checked = sub.disabled = false;
      credentials.cancel();
      editor.hidden = true;
      summary.hidden = false;
      change.focus({preventScroll:true});
    }));
    function stream(symbol, label, address, description) {
      return el('div', {class:'connection-line'}, icon(symbol),
        el('div', {}, el('small', {}, label), el('strong', {}, address), description));
    }
    async function load() {
      summary.replaceChildren(el('small',{role:'status'},'Загрузка подключения…'));
      try {
        const saved = await request('cameras/'+encodeURIComponent(camera.id)+'/connection',{signal});
        if (signal.aborted) return;
        clearSub.hidden = !saved.secondary;
        url.placeholder = 'Сейчас ' + saved.main;
        sub.placeholder = saved.secondary ? 'Сейчас ' + saved.secondary : 'Не задан';
        summary.replaceChildren(
          stream('live', 'Основной поток RTSP', saved.main, mainFormat),
          stream('zone', saved.secondary ? 'Второй поток для анализа' : 'Анализ движения',
            saved.secondary || 'Основной поток', secondaryFormat),
          stream(saved.authenticated ? 'lock' : 'unlock', 'Доступ к камере',
            saved.authenticated ? 'Сохранены данные для входа' : 'Без логина и пароля'),
          change);
      } catch {
        if (signal.aborted) return;
        summary.replaceChildren(el('p',{class:'warning', role:'status'},'Не удалось загрузить параметры подключения.'),
          btn('Повторить', load, 'refresh'), change);
      }
    }
    load();
  }
  function apply(data) {
    if (editor.hidden) return;
    for (const [key, control] of [['url',url], ['sub_url',sub]]) {
      const value = control.value.trim();
      if (control.disabled || !value) continue;
      const parsed = new URL(value);
      if (parsed.protocol !== 'rtsp:' || parsed.username || parsed.password || parsed.hash)
        throw new Error('Укажите RTSP-адрес без имени пользователя, пароля и фрагмента.');
      data[key] = value;
    }
    if (sub.disabled) data.sub_url = '';
    credentials.apply(data);
  }
  return {node:root, apply};
}
function cameraEditor(camera, section) {
  const c = camera ? cameraById(camera.id) : {};
  if (!c) return;
  const title = section === 'zones' ? 'Зоны движения' : section === 'quota' ? 'Квота камеры' :
    camera ? 'Настройки камеры' : 'Новая камера';
  const {box, close, signal} = modal(title);
  const name = input('text', {...cameraField, value:c.name, required:true, maxlength:64});
  const connection = !section && cameraConnection(camera, signal);
  const enabled = check('Подключаться к камере', !c.paused, () => {});
  const mode = select('Режим записи', modes, c.mode || 'motion');
  const pre = numeric(c.pre ?? 5, 0, 60), postroll = numeric(c.post ?? 90, 0, 3600);
  const priority = numeric(c.priority ?? 5, 1, 10), days = numeric(c.days || 0, 0, 3650);
  const quota = numeric(c.quota_mb ?? 0, 0, 1e9);
  quota.name = 'quota_mb';
  const zone = zoneEditor({camera:c.id && section !== 'quota' ? c : null, signal, request, el, btn, field, stamp, select});
  const warning = el('small', {class:'warning', role:'status'});
  const usage = el('small', {}, camera && 'Уже занято ' + sizeMB(c.used_mb));
  const quotaSection = el('div', {class:'quota-settings'},
    field('Квота камеры, МБ', quota, '0 — действует только общий лимит архива.'), usage, warning,
    section && el('small', {}, 'Квота ограничивает размер записей камеры и не резервирует место. Защищённые ролики занимают место и не удаляются автоматически. Если они исчерпают квоту, запись камеры приостановится.'));
  let system;
  function showQuota() {
    const value = Number(quota.value);
    const exceeds = value > 0 && value < c.used_mb;
    warning.textContent = exceeds ? 'Новая квота меньше текущего объёма. Старые незащищённые записи могут быть удалены.' :
      system && value > system.quota_mb ? 'Общий лимит архива меньше выбранной квоты.' : '';
  }
  quota.oninput = showQuota;
  if (section !== 'zones') request('system', {signal}).then(s => {
    system = s;
    usage.textContent = [camera && 'Уже занято ' + sizeMB(c.used_mb),
      'Общий лимит ' + sizeMB(s.quota_mb)].filter(Boolean).join(' · ');
    showQuota();
  }).catch(() => { /* Keep the editable per-camera limit available. */ });
  let content;
  if (section) content = [el('strong',{},c.name), section === 'quota' ? quotaSection : zone.node];
  else {
    box.classList.add('camera-dialog');
    const storage = el('details', {open:matchMedia('(min-width: 860px)').matches},
      el('summary', {}, 'Запись и хранение'),
      el('div', {class:'stack'}, quotaSection,
        el('div', {class:'pair'}, field('До движения, с', pre), field('После движения, с', postroll)),
        el('div', {class:'pair'}, field('Приоритет', priority, '1 — удалять первым'), field('Срок, дней', days, '0 — без ограничения')),
        el('small', {}, 'Если защищённые записи займут всю квоту, запись остановится.')));
    zone.node.addEventListener('toggle', () => { if (zone.node.open) storage.open = false; });
    storage.addEventListener('toggle', () => { if (storage.open) zone.node.open = false; });
    content = [
      el('div', {class:'camera-basics'}, field('Название', name), field('Режим записи', mode), enabled),
      el('div', {class:'camera-columns'}, connection.node, el('div', {}, zone.node, storage)),
    ];
  }
  const settings = formWithSubmit(camera ? 'Сохранить' : 'Добавить камеру', async () => {
    const latest = cameraById(c.id) || c;
    const data = {
      id:c.id, name:name.value.trim(), paused:!enabled.querySelector('input').checked, mode:mode.value, pre:+pre.value, post:+postroll.value,
      priority:+priority.value, days:+days.value, quota_mb:+quota.value, ...zone.read(),
    };
    if (section) {
      // Keep other settings intact if another administrator just updated them.
      const edited = section === 'quota' ? ['quota_mb'] : ['zones','sensitivity','local_exposure','headlight_filter'];
      for (const key of Object.keys(data)) if (!edited.includes(key)) data[key] = latest[key];
    }
    if (!section) connection.apply(data);
    if (data.quota_mb > 0 && data.quota_mb !== latest.quota_mb && data.quota_mb < latest.used_mb &&
        !confirm('Чтобы освободить место, служба может удалить старые незащищённые записи этой камеры. Сохранить квоту?')) return;
    await post('cameras', data);
    // A poll that started before the POST can still carry the old quota.
    if (inFlight) await inFlight;
    await refresh();
    if (signal.aborted) return;
    close();
    toast(camera ? 'Настройки сохранены' : 'Камера добавлена');
    render();
  }, ...content);
  settings.autocomplete = 'off';
  if (!section) {
    const save = settings.querySelector('button[type=submit]');
    settings.append(el('div', {class:'camera-actions'}, btn('Отмена', close), save));
  }
  box.append(settings);
  if (section === 'zones') {
    box.classList.add('zone-dialog');
    zone.node.open = true;
  } else if (section === 'quota') quota.focus();
  else if (!camera && matchMedia('(pointer: fine)').matches) name.focus();
}
function newPassword(signal) {
  const next = passwordInput(true, 'new_password');
  const confirm = passwordInput(true, 'confirm_password');
  signal.addEventListener('abort', () => { next.value = confirm.value = ''; }, {once:true});
  function read() {
    if (next.value !== confirm.value) {
      confirm.focus();
      throw new Error('Пароли не совпадают. Повторите новый пароль.');
    }
    if ([...next.value].length < 12) {
      next.focus();
      throw new Error('Введите не менее 12 символов.');
    }
    return next.value;
  }
  const fields = [field('Новый пароль', next, 'От 12 до 128 символов'), field('Повторите новый пароль', confirm)];
  return {fields, read, next};
}
function changePassword() {
  const {box, close, signal} = modal('Сменить пароль');
  const account = input('text', {name:'username', value:state.user.name, readonly:true, autocomplete:'username'});
  const current = passwordInput(false, 'current_password');
  const password = newPassword(signal);
  signal.addEventListener('abort', () => { current.value = ''; }, {once:true});
  const form = formWithSubmit('Сохранить пароль', async () => {
    const value = password.read();
    if (current.value === value) {
      password.next.focus();
      throw new Error('Новый пароль должен отличаться от текущего.');
    }
    try {
      await post('password', {current_password:current.value, new_password:value});
    } catch (e) {
      current.value = '';
      if (e.status === 403) {
        current.focus();
        throw new Error('Неверный текущий пароль.');
      }
      throw e;
    }
    if (!signal.aborted) close();
    if (state.user) {
      // Reload the owner's new account revision before any further edits.
      if (state.user.admin && state.section === 'system') render();
      toast('Пароль изменён. Остальные сеансы завершены.');
      // Changing the password revokes all push subscriptions. Only this
      // authenticated browser can restore its existing subscription now.
      syncAlerts(true);
    }
  }, field('Имя пользователя', account), field('Текущий пароль', current), ...password.fields,
  el('small', {}, 'Запомненные входы будут сброшены. Этот сеанс останется открытым не дольше 12 часов. На других устройствах потребуется войти заново.'));
  box.append(form);
  current.focus();
}
function viewerScope(user, onChange) {
  const cams = ordered();
  const ids = new Set(user?.cameras || []);
  const all = cams.length > 0 && cams.every(c => ids.has(c.id));
  const options = {selected:'Выбранные камеры', all:'Все текущие камеры', owner:'Полные права'};
  const scope = select('Права доступа', options, user?.admin ? 'owner' : all ? 'all' : 'selected', update);
  const hint = el('small', {role:'status'});
  const choices = el('fieldset', {}, el('legend', {}, 'Камеры для просмотра'),
    cams.map(c => check(c.name, ids.has(c.id), e => {
      if (e.target.checked) ids.add(c.id);
      else ids.delete(c.id);
    })), !cams.length && el('small', {}, 'Камер пока нет. Доступ можно настроить позже.'));
  function update() {
    choices.hidden = scope.value !== 'selected';
    hint.className = scope.value === 'owner' ? 'warning' : '';
    hint.textContent = {
      selected:'Зритель видит эфир, архив и события отмеченных камер. Без отметок камеры будут недоступны.',
      all:'Зритель видит эфир, архив и события всех текущих камер. Доступ к новым камерам нужно дать отдельно.',
      owner:'Владелец управляет всеми камерами, в том числе новыми, архивом и пользователями. Он может изменить ваш пароль или удалить ваш аккаунт.',
    }[scope.value];
    onChange(scope.value === 'owner');
  }
  function read() {
    const admin = scope.value === 'owner';
    const cameras = cams.filter(c => !admin && (scope.value === 'all' || ids.has(c.id))).map(c => c.id);
    if (user && admin === user.admin && cameras.length === user.cameras.length &&
        cameras.every(id => user.cameras.includes(id))) throw new Error('Права доступа не изменились.');
    return {admin, cameras};
  }
  update();
  return {fields:[field('Права доступа', scope), hint, choices], read};
}
function userEditor(user, mode = 'access') {
  const deleting = mode === 'remove', reset = mode === 'password';
  const self = user?.name === state.user.name;
  const title = !user ? 'Новый пользователь' : deleting ? 'Удалить аккаунт?' :
    reset ? 'Задать новый пароль' : 'Изменить права';
  const {box, close, signal} = modal(title);
  const name = input('text', {...cameraField, required:true, maxlength:64, name:'account'});
  const password = (!user || reset) && newPassword(signal);
  const current = passwordInput(false, 'current_password');
  const verify = field('Ваш пароль', current, 'Подтвердите действие паролем аккаунта «' + state.user.name + '».');
  signal.addEventListener('abort', () => { current.value = ''; }, {once:true});
  function requirePassword(admin) {
    verify.hidden = current.disabled = !(admin || user?.admin);
    if (current.disabled) current.value = '';
  }
  requirePassword(false);
  const scope = !deleting && !reset && viewerScope(user, requirePassword);
  const notice = self ? deleting ?
    'Вы потеряете доступ к системе. Все ваши сеансы завершатся, а подписки на уведомления будут удалены. Записи и настройки камер сохранятся.' :
    'После смены прав вы выйдете из системы и потеряете доступ к управлению. Вернуть полные права сможет другой владелец.' :
    deleting ? 'Пользователь потеряет доступ ко всем камерам. Записи и настройки камер сохранятся.' :
    'Все сеансы этого пользователя завершатся. Для получения уведомлений ему потребуется войти заново.';
  const refreshList = btn('Обновить список', () => { close(); render(); }, 'refresh');
  refreshList.hidden = true;
  const label = deleting ? 'Удалить аккаунт' : reset ? 'Сохранить пароль' : user ? 'Сохранить права' : 'Создать аккаунт';
  const form = formWithSubmit(label, async () => {
    const data = {name:user?.name ?? name.value.trim(), revision:user?.revision};
    if (!deleting) {
      data.password = password ? password.read() : '';
      Object.assign(data, reset ? {admin:user.admin, cameras:user.cameras} : scope.read());
    }
    if (!current.disabled) data.current_password = current.value;
    try {
      await post(deleting ? 'users/remove' : 'users', data);
    } catch (e) {
      current.value = '';
      if (e.status === 403 && !current.disabled) {
        current.focus();
        throw new Error('Неверный пароль вашего аккаунта.');
      }
      if (e.status === 409 && !user) throw new Error('Имя уже занято. Выберите другое.');
      if (e.status === 412 || e.status === 409) {
        refreshList.hidden = false;
        throw new Error(e.status === 409 ? 'В системе должен остаться хотя бы один владелец.' :
          'Данные пользователя изменились. Обновите список и проверьте права.');
      }
      throw e;
    }
    if (!signal.aborted) close();
    if (self) {
      if (deleting && state.user) {
        try { localStorage.removeItem(preferenceKey()); } catch { /* Storage may be disabled. */ }
      }
      history.replaceState(null, '', location.pathname);
      login(false, deleting ? 'Ваш аккаунт удалён.' : 'Ваши права изменены. Войдите заново.');
    } else if (state.user) {
      if (state.section === 'system') render();
      toast(deleting ? 'Аккаунт удалён' : reset ? 'Пароль изменён' : user ? 'Права обновлены' : 'Аккаунт создан');
    }
  }, user ? el('strong', {}, user.name) : field('Имя пользователя', name),
  ...(password ? password.fields : []), ...(scope ? scope.fields : []),
  user && el('small', {class:self || deleting ? 'warning' : ''}, notice), verify);
  if (deleting) form.querySelector('button[type=submit]').className = 'remove-account';
  form.autocomplete = 'off';
  box.append(form, refreshList);
  if (!user) name.focus();
  else if (reset) password.next.focus();
}
function userSettings(users) {
  const owners = users.filter(u => u.admin).length;
  const rows = users.map(user => {
    const self = state.user.name === user.name;
    const last = user.admin && owners === 1;
    const role = user.admin ? 'Владелец · полные права' : 'Зритель · доступно камер ' + user.cameras.length;
    const rights = btn('Права', () => userEditor(user), 'edit');
    const remove = btn('Удалить', () => userEditor(user, 'remove'), null, 'remove-account');
    remove.disabled = rights.disabled = last;
    return el('div', {class:'config-row account-row'},
      el('div', {}, el('strong', {}, user.name, self && el('span', {}, ' · вы')), el('small', {}, role)),
      el('div', {class:'row wrap'}, rights, btn('Пароль', self ? changePassword : () => userEditor(user, 'password'), 'lock'), remove),
      last && el('small', {}, 'Чтобы удалить этот аккаунт или изменить его права, сначала назначьте другого владельца.'));
  });
  return el('section', {class:'card user-settings'},
    el('div', {class:'row between wrap'}, el('h2', {}, 'Пользователи'),
      btn('Добавить', () => userEditor(), 'add')), rows);
}

function cameraSettings() {
  const order = ordered();
  function move(i, step) {
    const target = i + step;
    [order[i],order[target]] = [order[target],order[i]];
    preference('order', order.map(x => x.id));
    updateCameraSelect();
    render();
    byId('sort-' + target).focus();
  }
  const rows = order.map((c, i) => {
    const up = action('up', 'Переместить выше', () => move(i,-1));
    const down = action('down', 'Переместить ниже', () => move(i,1));
    up.disabled = i === 0;
    down.disabled = i === order.length - 1;
    const favorite = (state.prefs.favorites || []).includes(c.id);
    const star = action('star', 'Избранное', () => {
      const set = new Set(state.prefs.favorites || []);
      if (favorite) set.delete(c.id);
      else set.add(c.id);
      preference('favorites', [...set]);
      render();
      byId('sort-' + i).focus();
    });
    star.setAttribute('aria-pressed', String(favorite));
    star.id = 'sort-' + i;
    const info = el('div', {class:'config-row'}, el('div', {class:'grow'},
      el('strong', {}, c.name), el('small', {}, modes[c.mode]),
      el('small', {'data-camera':c.id}, connection(c))),
      el('div', {class:'row tight'}, star, up, down,
        state.user.admin && action('edit', 'Настроить ' + c.name, () => cameraEditor(c))));
    const tools = state.user.admin && el('div', {class:'camera-tools'},
      el('small', {'data-usage':c.id}, cameraUsage(c)),
      el('div', {class:'row wrap'},
        btn('Зоны движения', () => cameraEditor(c, 'zones'), 'zone'),
        btn('Квота', () => cameraEditor(c, 'quota'), 'archive')));
    return el('div', {class:'camera-settings'}, info, tools);
  });
  return el('section', {class:'card'}, el('div', {class:'row wrap between'},
    el('h2', {}, 'Камеры'), state.user.admin && btn('Добавить', () => cameraEditor(), 'add', 'primary')),
    rows.length ? rows : el('p', {}, 'Нет доступных камер'));
}
function storageSettings(system) {
  const quota = numeric(system.quota_mb, 1, 1e9), reserve = numeric(system.reserve_mb, 0, 1e9);
  const form = formWithSubmit('Сохранить', async () => {
    if ((+quota.value < system.used_mb || +reserve.value > system.free_mb) && !confirm('Изменение лимитов может привести к удалению старых записей. Продолжить?')) return;
    await post('system', {quota_mb:+quota.value, reserve_mb:+reserve.value});
    toast('Параметры хранения сохранены');
    render();
  }, el('div', {class:'pair'}, field('Общая квота, МБ', quota), field('Резерв, МБ', reserve)));
  const meter = el('progress', {'aria-label':'Использовано'});
  const info = el('p', {});
  const error = el('p', {class:'error'});
  const details = el('small', {});
  const node = el('section', {class:'card stack total-storage'}, el('h2', {}, 'Общий архив'),
    error, meter, info,
    el('details', {}, el('summary', {}, 'Общий лимит и резерв'),
      el('small', {class:'storage-note'}, 'Общий лимит действует на все камеры вместе. Резерв оставляет свободное место на диске. Защищённые ролики учитываются в лимите. 1 МБ = 1 000 000 байт.'), form),
    details);
  function update(s) {
    // Don't reset an administrator's in-progress edits on the next poll.
    if (+quota.value === system.quota_mb) quota.value = s.quota_mb;
    if (+reserve.value === system.reserve_mb) reserve.value = s.reserve_mb;
    system = s;
    error.textContent = s.ready ? '' : 'Хранилище недоступно';
    meter.max = s.quota_mb;
    meter.value = s.used_mb;
    info.textContent = 'Занято ' + sizeMB(s.used_mb) + ' из ' + sizeMB(s.quota_mb) + '. На диске свободно ' + sizeMB(s.free_mb) + '.';
    details.textContent = 'OpenNVR ' + s.version + (s.hevc ? ' · H.264, H.265' : ' · H.264') +
      ' · Время работы ' + Math.floor(s.uptime/3600) + ' ч ' + Math.floor(s.uptime/60)%60 + ' мин' +
      (s.resident_kib ? ' · Память службы ' + Math.ceil(s.resident_kib/1024) + ' МиБ' : '');
  }
  update(system);
  return {node, update, failed() { error.textContent = 'Не удалось обновить сведения об архиве'; }};
}
let installPrompt;
window.addEventListener('beforeinstallprompt', event => {
  event.preventDefault();
  installPrompt = event;
  if (byId('install')) byId('install').hidden = false;
});
function systemView({root, signal}) {
  const timezones = Intl.supportedValuesOf?.('timeZone') || [];
  const zones = Object.fromEntries([...new Set([zone, 'UTC', ...timezones])].map(x => [x, x]));
  const tz = select('Часовой пояс', zones, zone, e => {
    const today = state.day === day();
    setZone(e.target.value);
    preference('zone', zone);
    syncAlerts();
    if (today) state.day = day();
    navigate('system');
  });
  const install = btn('Установить на устройство', async () => {
    const prompt = installPrompt;
    installPrompt = null;
    install.hidden = true;
    if (prompt) await prompt.prompt();
  }, 'download');
  install.hidden = !installPrompt;
  install.id = 'install';
  const profile = el('section', {class:'card stack profile'}, el('h2', {}, 'Профиль'),
    el('div', {class:'row between wrap'}, el('span', {}, state.user.name), btn('Выйти', logout, 'exit')),
    btn('Сменить пароль', changePassword, 'lock'),
    field('Часовой пояс', tz), install);
  const list = cameraSettings();
  const left = el('div', {class:'stack'}, list);
  const right = el('div', {class:'stack'}, profile);
  root.append(el('div', {class:'columns system-grid'}, left, right));
  function retry(target) {
    if (!signal.aborted) target.append(btn('Повторить загрузку', render, 'refresh'));
  }
  let storage, pending = false;
  async function loadStorage() {
    if (pending || state.offline) return;
    pending = true;
    try {
      const s = await request('system', {signal});
      if (storage) storage.update(s);
      else {
        storage = storageSettings(s);
        right.prepend(storage.node);
      }
    } catch {
      if (storage) storage.failed();
      else retry(right);
    } finally { pending = false; }
  }
  if (state.user.admin) {
    loadStorage();
    request('users', {signal}).then(users => {
      if (!signal.aborted) left.append(userSettings(users));
    }).catch(() => retry(left));
  }
  return {update() {
    if (storage) loadStorage();
    for (const row of list.querySelectorAll('[data-usage]')) {
      const c = cameraById(row.dataset.usage);
      row.textContent = c ? cameraUsage(c) : 'Нет данных';
    }
    for (const row of list.querySelectorAll('[data-camera]')) {
      const c = cameraById(row.dataset.camera);
      row.textContent = c ? connection(c) + (c.last_saved ? ' · Запись ' + stamp(c.last_saved) : '') : 'Нет данных';
    }
  }};
}

function canNotify() { return isSecureContext && typeof window.Notification?.requestPermission === 'function'; }
function permitted() { return canNotify() && Notification.permission === 'granted'; }
function appleMobile() {
  // Desktop WebKit can also expose standalone with a value of false.
  return navigator.standalone === true || /iPhone|iPad|iPod/.test(navigator.userAgent) ||
    (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1);
}
function permissionHint() {
  const ios = appleMobile();
  if (!isSecureContext) return 'Для уведомлений откройте OpenNVR по HTTPS с действующим сертификатом.';
  if (ios && !navigator.standalone && !matchMedia('(display-mode: standalone)').matches) {
    return 'На iPhone и iPad откройте эту страницу в Safari. Нажмите «Поделиться» → «На экран Домой». Если есть переключатель «Открывать как веб-приложение», включите его. Запустите OpenNVR с экрана «Домой», войдите и откройте «Уведомления». Разрешите оповещения и нажмите «Включить в фоне».';
  }
  if (!canNotify()) return ios ? 'Для уведомлений нужна iOS или iPadOS 16.4 или новее. Запустите OpenNVR с экрана «Домой».'
    : 'В этом браузере уведомления недоступны. Вы можете просматривать события в журнале.';
  if (Notification.permission === 'denied') return ios ?
    'Разрешите уведомления в «Настройки» → «Уведомления» → OpenNVR и вернитесь в приложение.' :
    'Разрешите уведомления для этого сайта в настройках браузера и вернитесь на страницу.';
  return '';
}
async function notify(title, options) {
  const reg = await navigator.serviceWorker?.getRegistration();
  if (reg?.active && reg.scope === new URL('./',location.href).href) return reg.showNotification(title, options);
  const item = new Notification(title, options);
  item.onclick = () => {
    window.focus();
    if (state.user && options.data) navigate('events', options.data.camera, options.data.start);
    item.close();
  };
}
const defaultTypes = ['motion','offline','stalled','online','storage','auth'];
function canPush() {
  return canNotify() && 'serviceWorker' in navigator && 'PushManager' in window;
}
async function registration() {
  let reg = await navigator.serviceWorker.getRegistration();
  // On the first Home Screen launch registration can still be installing.
  if (!reg?.active) reg = await Promise.race([
    navigator.serviceWorker.ready, new Promise(resolve => setTimeout(resolve, 4000)),
  ]);
  if (!reg?.active || reg.scope !== new URL('./', location.href).href)
    throw new Error('Веб-приложение ещё не готово. Перезагрузите страницу.');
  return reg.pushManager;
}
function saveAlerts(patch) {
  preference('alerts', {...(state.prefs.alerts || {}), ...patch});
}
let syncTimer, confirmedDevice, pushRevision = 0;
function backgroundActive() {
  return Boolean(confirmedDevice && confirmedDevice === state.prefs.alerts?.device);
}
function pushKey(key) {
  return Uint8Array.from(atob(key.replaceAll('-', '+').replaceAll('_', '/')), c => c.charCodeAt(0));
}
// Load the key in advance so the tap itself calls PushManager.subscribe().
// Safari can lose the user gesture if it has to wait for a network request.
async function preparePush(signal, info) {
  const manager = await registration();
  const {key} = info || await request('push', {signal});
  const bytes = pushKey(key);
  // A previous account, a revoked endpoint or a rotated VAPID key can
  // otherwise cause subscribe() to return the same unusable subscription.
  const old = await manager.getSubscription();
  if (old && !signal.aborted && !state.prefs.alerts?.device) await old.unsubscribe();
  return () => manager.subscribe({userVisibleOnly:true, applicationServerKey:bytes});
}
async function subscribe(pending) {
  const scope = session.signal;
  const revision = pushRevision;
  const previous = state.prefs.alerts?.device;
  const current = () => !scope.aborted && revision === pushRevision && previous === state.prefs.alerts?.device;
  const subscription = pending ? await pending : await (await registration()).getSubscription();
  if (!current()) return;
  if (!subscription) {
    await disableAlerts(true);
    throw new Error('Включите фоновую доставку ещё раз.');
  }
  const cfg = state.prefs.alerts || {};
  const cameras = state.cameras.map(x => x.id).filter(id => !cfg.cameras || cfg.cameras.includes(id));
  const quiet = cfg.start && cfg.end;
  const {id} = await post('push', {
    action:'subscribe', subscription:subscription.toJSON(), cameras,
    types:cfg.types || defaultTypes, start:quiet ? cfg.start : '', end:quiet ? cfg.end : '', zone,
  });
  if (current()) {
    saveAlerts({enabled:true, device:id});
    confirmedDevice = id;
    view?.subscription?.();
  }
}
function syncAlerts(revoked = false) {
  if (revoked) confirmedDevice = null;
  else if (!backgroundActive()) return;
  if (revoked && state.prefs.alerts?.device && !canPush()) saveAlerts({device:null});
  if (!state.prefs.alerts?.device || !canPush()) return;
  const {signal} = session;
  clearTimeout(syncTimer);
  syncTimer = setTimeout(async () => {
    if (signal.aborted || !state.prefs.alerts?.device) return;
    try { await subscribe(); }
    catch {
      if (signal.aborted) return;
      confirmedDevice = null;
      if (revoked) saveAlerts({device:null});
      if (state.section === 'alerts' && !state.prefs.alerts?.device) render();
      else view?.subscription?.();
      toast('Сервер не подтвердил настройки фоновой доставки');
    }
  }, 450);
}
async function disableAlerts(keepLocal = false) {
  pushRevision++;
  clearTimeout(syncTimer);
  const scope = session.signal;
  const id = state.prefs.alerts?.device;
  if (id) {
    try { await post('push', {action:'unsubscribe',id}); }
    catch (e) { if (e.status !== 404) throw e; }
    if (!scope.aborted && canPush()) {
      try {
        const manager = await registration();
        const sub = await manager.getSubscription();
        if (sub && !scope.aborted) await sub.unsubscribe();
      } catch {
        // The server already removed the endpoint. preparePush retries the
        // local cleanup before the next registration gesture.
      }
    }
  }
  if (!scope.aborted) {
    confirmedDevice = null;
    saveAlerts({enabled:keepLocal,device:null});
  }
}
async function checkDevice(signal, showCounts) {
  const device = state.prefs.alerts?.device;
  const revision = pushRevision;
  const current = () => !signal.aborted && revision === pushRevision && device === state.prefs.alerts?.device;
  const info = (device || showCounts) && await request('push', {signal, pushDevice:device});
  if (!current()) return;
  showCounts?.(info);
  if (!canPush() || (!device && showCounts && state.prefs.alerts?.enabled)) return;
  const manager = await registration();
  const sub = await manager.getSubscription();
  if (!current()) return;
  if (!device) {
    // One browser subscription per service worker scope. Do not retain the
    // previous account's feed after signing in to a different account.
    if (sub) await sub.unsubscribe();
    return;
  }
  const previous = sub?.options?.applicationServerKey;
  const bytes = pushKey(info.key);
  const sameKey = !previous || (previous.byteLength === bytes.length &&
    new Uint8Array(previous).every((v, i) => v === bytes[i]));
  if (!sub || !sameKey || info.registered === false) {
    await disableAlerts(true);
    if (signal.aborted) return;
    if (state.section === 'alerts') render();
    toast('Подписка устарела. Включите доставку в фоне заново.');
    return;
  }
  if (info.registered && permitted()) {
    const first = !backgroundActive();
    confirmedDevice = device;
    if (first && byId('view')) syncAlerts();
  } else confirmedDevice = null;
  view?.subscription?.();
}
async function restorePush(signal) {
  if (!canPush()) return;
  try {
    await checkDevice(signal);
  } catch { /* Local notifications remain available without a service worker. */ }
}
function alertsView({root, signal}) {
  const cfg = state.prefs.alerts || {}, opts = [{motion:'Движение'}, {offline:'Нет связи',stalled:'Кадр застыл'},
    {online:'Связь восстановлена'}, {storage:'Ошибка записи',auth:'Отказ в доступе'}];
  const set = patch => { saveAlerts(patch); showFilters(); syncAlerts(); };
  const cams = new Set(state.cameras.map(x => x.id).filter(id => !cfg.cameras || cfg.cameras.includes(id)));
  const types = new Set(cfg.types ?? opts.flatMap(x => Object.keys(x)));
  const start = input('time', {value:cfg.start || '', 'aria-label':'Начало тихих часов'});
  const end = input('time', {value:cfg.end || '', 'aria-label':'Конец тихих часов'});
  function saveQuiet() { set({start:start.value, end:end.value}); }
  start.onchange = end.onchange = saveQuiet;
  const enabled = permitted() && cfg.enabled;
  const hint = permissionHint();
  const canEnable = enabled && !cfg.device && canPush() && !hint;
  const warning = el('p', {class:'warning', role:'status'}, hint);
  const status = el('p', {}, enabled && cfg.device ? 'Проверяем подписку…' : '');
  const counts = el('small', {}, 'Проверяем подписки аккаунта…');
  const filters = el('small', {class:'warning', role:'status'});
  function showFilters() {
    filters.textContent = !cams.size || !types.size ?
      'События не будут приходить. Выберите хотя бы одну камеру и один тип события.' :
      Boolean(start.value) !== Boolean(end.value) ? 'Для тихих часов укажите оба значения времени.' : '';
  }
  function subscription() {
    status.textContent = !enabled ? 'Оповещения выключены.' :
      backgroundActive() ? 'Подписка на этом устройстве подтверждена сервером и сохранится после выхода из аккаунта.' :
      cfg.device ? 'Фоновая подписка не подтверждена. Пока панель открыта, оповещения работают локально.' :
      'Оповещения приходят, пока панель открыта и видна.';
  }
  if (!cfg.device || !enabled) subscription();
  showFilters();
  const permission = canNotify() && Notification.permission;
  let requesting = false;
  function checkPermission() {
    if (document.hidden || requesting) return;
    if (permission !== (canNotify() && Notification.permission)) render();
    else inspect();
  }
  window.addEventListener('focus', checkPermission, {signal});
  document.addEventListener('visibilitychange', checkPermission, {signal});
  const activate = btn(enabled || cfg.device ? 'Отключить оповещения' : 'Включить оповещения', async () => {
    activate.disabled = test.disabled = requesting = true;
    try {
      if (enabled || cfg.device) await disableAlerts();
      else {
        const result = permitted() ? 'granted' : await Notification.requestPermission();
        if (signal.aborted) return;
        if (result !== 'granted') {
          warning.textContent = permissionHint() || 'Разрешение не получено. Нажмите «Включить оповещения» ещё раз.';
          return;
        }
        saveAlerts({enabled:true});
      }
      if (!signal.aborted) render();
    } catch { warning.textContent = permissionHint() || 'Не удалось изменить настройку. Попробуйте ещё раз.'; }
    finally { activate.disabled = test.disabled = requesting = false; }
  }, 'alerts', enabled ? '' : 'primary');
  activate.disabled = Boolean(hint && !cfg.device && !enabled);
  let startPush;
  const background = btn('Включить в фоне', async () => {
    if (!startPush) { prepare(); return; }
    activate.disabled = background.disabled = test.disabled = requesting = true;
    warning.textContent = '';
    try {
      await subscribe(startPush());
      if (!signal.aborted) {
        render();
        toast('Фоновая доставка включена. Нажмите «Проверить доставку».');
      }
    } catch (e) {
      warning.textContent = permissionHint() || (e.status === 429 ?
        'Достигнут лимит подписок. Отключите уведомления на неиспользуемом устройстве.' : e.status === 503 ?
        'На сервере недоступна фоновая доставка. Повторите попытку позже.' :
        'Не удалось включить фоновую доставку. Проверьте подключение к интернету и разрешения.');
    } finally { activate.disabled = background.disabled = test.disabled = requesting = false; }
  }, null, 'primary');
  async function prepare(info) {
    background.disabled = true;
    background.textContent = 'Подключение…';
    warning.textContent = '';
    try {
      startPush = await preparePush(signal, info);
      background.textContent = 'Включить в фоне';
    } catch (e) {
      background.textContent = 'Повторить подключение';
      warning.textContent = e.status === 503 ? 'На сервере недоступна фоновая доставка. Повторите попытку позже.' :
        'Не удалось подготовить фоновую доставку. Проверьте подключение и перезагрузите страницу.';
    } finally { background.disabled = false; }
  }
  const test = btn(cfg.device ? 'Проверить доставку' : 'Проверить на устройстве', async () => {
    warning.textContent = '';
    activate.disabled = test.disabled = requesting = true;
    try {
      if (cfg.device) {
        await post('push',{action:'test',id:state.prefs.alerts.device});
        if (!signal.aborted) toast('Служба push приняла тест. Проверьте уведомления на устройстве.');
      } else await notify('OpenNVR', {body:'Проверка уведомлений'});
    } catch (e) {
      if (signal.aborted) return;
      if (e.status === 404 || e.status === 410) {
        try {
          await disableAlerts(true);
          if (!signal.aborted) {
            render();
            toast('Подписка устарела. Включите доставку в фоне заново.');
          }
        } catch {
          warning.textContent = 'Подписка устарела. Отключите оповещения и подключите их заново.';
        }
        return;
      }
      warning.textContent = permissionHint() || (e.status === 429 ? 'Подождите немного и повторите проверку.' :
        e.status === 502 ? 'Служба push отклонила запрос. Проверьте время на сервере и настройки VAPID.' :
        e.status === 503 ? 'Служба push временно недоступна. Проверьте доступ сервера к интернету.' :
        'Не удалось показать уведомление. Проверьте разрешения.');
    } finally { activate.disabled = test.disabled = requesting = false; }
  });
  let inspecting = false;
  async function inspect() {
    if (inspecting || signal.aborted) return;
    inspecting = true;
    if (canEnable) background.disabled = true;
    try {
      await checkDevice(signal, info => {
        counts.textContent = Number.isSafeInteger(info.total) ?
          'Подписки аккаунта на сервере — ' + info.total + ', через Apple — ' + info.apple + ' (iPhone, iPad или Mac).' : '';
        if (canEnable) prepare(info);
      });
      if (!signal.aborted) subscription();
    } catch {
      if (signal.aborted) return;
      confirmedDevice = null;
      counts.textContent = 'Не удалось проверить подписки аккаунта.';
      if (canEnable) {
        background.textContent = 'Повторить подключение';
        background.disabled = false;
      }
      subscription();
    } finally { inspecting = false; }
  }
  inspect();

  const choices = opts.map(option => {
    const keys = Object.keys(option);
    return check(Object.values(option).join(' / '), types.has(keys[0]), e => {
      for (const k of keys) {
        if (e.target.checked) types.add(k);
        else types.delete(k);
      }
      set({types:[...types]});
    });
  });
  const settings = el('section', {class:'card stack alert-settings'},
    el('h2', {}, 'На этом устройстве'), status, counts,
    !enabled && !hint && canPush() && el('small', {}, 'Сначала разрешите оповещения. Затем нажмите «Включить в фоне», чтобы получать их при закрытой панели.'),
    canEnable && el('small', {}, 'Для фоновой доставки нужен интернет. Служба браузера получает зашифрованные уведомления без фотографий.'),
    el('small', {}, 'На экране блокировки могут быть видны название камеры, событие и время.'),
    enabled && !cfg.device && !canPush() && el('small', {}, 'В этом браузере нет поддержки фоновой доставки.'),
    el('div', {class:'row wrap'}, canEnable && background, enabled && test, activate), warning,
    filters,
    el('fieldset', {}, el('legend', {}, 'Типы событий'), choices),
    el('fieldset', {}, el('legend', {}, 'Камеры'), ordered().map(c => check(c.name, cams.has(c.id), e => {
      if (e.target.checked) cams.add(c.id);
      else cams.delete(c.id);
      set({cameras:[...cams]});
    }))),
    el('div', {class:'pair'}, field('Тишина с', start), field('до', end)),
    el('small', {}, 'Часовой пояс ' + zone + '. Оставьте время пустым, чтобы получать уведомления круглосуточно.'));
  const feed = el('div', {});
  root.append(el('div', {class:'columns'}, el('section', {class:'card'}, el('h2', {}, 'Последние события'), feed), settings));
  function alerts(events) {
    const rows = events.filter(e => !state.camera || e.camera === state.camera)
      .sort((a,b) => b.start - a.start).slice(0,30)
      .map(e => btn(el('span', {}, eventNames[e.kind] || 'Событие',
        el('small', {}, [state.cameras.find(c => c.id === e.camera)?.name, stamp(e.start)].filter(Boolean).join(' · '))),
        () => navigate('events',e.camera,e.start), 'events', 'list-row'));
    feed.replaceChildren(...(rows.length ? rows : [el('p',{},'Новых уведомлений нет')]));
  }
  if (latest) alerts(latest);
  else feed.append(el('p', {}, 'Загрузка…'));
  return {alerts, subscription, alertsFailed() { feed.replaceChildren(el('p',{class:'error'},'Не удалось загрузить уведомления')); }};
}

let latest, lastPoll;
async function pollAlerts(signal) {
  const cfg = state.prefs.alerts || {};
  if (state.section !== 'alerts' && (backgroundActive() || !cfg.enabled || !permitted())) return;
  let events;
  try { events = await request('notifications', {signal}); }
  catch {
    if (!signal.aborted) view?.alertsFailed?.();
    return;
  }
  if (signal.aborted) return;
  const prior = latest, now = Date.now(), gap = now - lastPoll;
  latest = events;
  lastPoll = now;
  view?.alerts?.(events);
  const hm = time(now).slice(0,5);
  const {start, end} = cfg;
  if (!prior || backgroundActive() || !cfg.enabled || !permitted() || document.hidden ||
      (start && end && (start < end ? hm >= start && hm < end : start !== end && (hm >= start || hm < end)))) return;
  const fresh = [];
  for (const e of events) {
    if (cfg.cameras && !cfg.cameras.includes(e.camera)) continue;
    const old = prior.find(p => p.id === e.id);
    const restored = old && !old.end && e.end && ['offline','stalled','auth'].includes(e.kind);
    const kind = restored ? 'online' : e.kind;
    if ((old && !restored) || (cfg.types ? !cfg.types.includes(kind) : !defaultTypes.includes(kind))) continue;
    const camera = state.cameras.find(c => c.id === e.camera);
    if (!camera || (restored && camera.paused)) continue;
    fresh.push({camera:e.camera, name:camera.name, kind, start:restored ? e.end : e.start});
  }
  if (!fresh.length) return;
  try {
    const group = gap > 30000 || fresh.length > 3 || fresh.some(e => now - e.start > 30000);
    const messages = group ? [{kind:'summary', count:fresh.length,
      latest:fresh.reduce((a,b) => a.start >= b.start ? a : b)}] : fresh;
    for (const payload of messages) {
      if (signal.aborted) return;
      const message = cameraNotification({...payload, zone});
      if (!message) continue;
      const {title, ...options} = message;
      await notify(title, options);
    }
  } catch { toast('Браузер не смог показать уведомление'); }
}
let inFlight, timer;
function refresh() {
  if (!state.user || document.hidden) return;
  if (inFlight) return inFlight;
  const signal = session.signal;
  clearTimeout(timer);
  inFlight = (async () => {
    try {
      const cameras = await request('cameras', {signal});
      if (signal.aborted) return;
      const wasOffline = state.offline;
      online(false);
      const signature = list => JSON.stringify(list.map(c => [c.id,c.name,c.mode]));
      const changed = signature(cameras) !== signature(state.cameras);
      state.cameras = cameras;
      cameraUpdates.dispatchEvent(new Event('change'));
      if (!current()) state.camera = cameras.find(c => c.id === state.prefs.current)?.id || ordered()[0]?.id || null;
      if (!byId('view')) { shell(); followLink(); }
      else if (changed) {
        syncAlerts();
        navigate(state.section, state.camera, state.at);
      } else if (wasOffline && state.section !== 'system') render();
      view?.update?.();
      await pollAlerts(signal);
    } catch {
      if (signal.aborted) return;
      if (!byId('view')) app.replaceChildren(empty('Сервер недоступен', 'Подключение возобновится автоматически.',btn('Повторить', refresh)));
      online(true);
      cameraUpdates.dispatchEvent(new Event('change'));
      view?.update?.();
    } finally {
      if (!signal.aborted) {
        inFlight = null;
        if (!document.hidden) timer = setTimeout(refresh, 5000);
      }
    }
  })();
  return inFlight;
}
async function start(auth) {
  if (!auth.user) { login(auth.setup); return; }
  clearSession();
  session = new AbortController();
  inFlight = latest = null;
  clearTimeout(timer);
  const {signal} = session;
  signal.addEventListener('abort', () => clearTimeout(timer), {once:true});
  state.user = auth.user;
  state.csrf = auth.csrf;
  try { state.prefs = JSON.parse(localStorage.getItem(preferenceKey())) || {}; }
  catch { state.prefs = {}; }
  try { setZone(state.prefs.zone); }
  catch { setZone(); }
  window.addEventListener('online', refresh, {signal});
  window.addEventListener('offline', () => { online(true); view?.update?.(); }, {signal});
  window.addEventListener('hashchange', followLink, {signal});
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) clearTimeout(timer);
    else refresh();
  }, {signal});
  app.append(empty('Загрузка камер…'));
  await refresh();
  if (!signal.aborted && state.section !== 'alerts') restorePush(signal);
}
async function boot() {
  window.removeEventListener('online', boot);
  try { await start(await request('session')); }
  catch {
    app.replaceChildren(empty('Сервер недоступен', 'Проверьте подключение к сети.', btn('Повторить', boot, 'refresh'), 'gap'));
    window.addEventListener('online', boot, {once:true});
  }
}
if ('serviceWorker' in navigator) navigator.serviceWorker.register('./sw.js').catch(() => {});
boot();
