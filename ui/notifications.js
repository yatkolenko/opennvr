// Shared by the dashboard and the classic service worker. A push can arrive
// with no open windows, no network connection to the recorder and no session.
const notificationLabels = {
  motion:'Движение', offline:'Нет связи', online:'Связь восстановлена',
  auth:'Отказ в доступе', stalled:'Кадр застыл', storage:'Ошибка записи',
};

function notificationTime(start, zone) {
  const options = {day:'2-digit', month:'2-digit', hour:'2-digit', minute:'2-digit',
    second:'2-digit', hourCycle:'h23'};
  let format;
  try { format = new Intl.DateTimeFormat('ru-RU', {...options, timeZone:zone}); }
  catch { format = new Intl.DateTimeFormat('ru-RU', options); }
  const parts = Object.fromEntries(format.formatToParts(start).map(p => [p.type, p.value]));
  return parts.day + '.' + parts.month + ' · ' + parts.hour + ':' + parts.minute + ':' + parts.second;
}

function cameraNotification(payload) {
  if (typeof payload?.kind !== 'string') return;
  const summary = payload.kind === 'summary';
  const count = summary && Number.isSafeInteger(payload.count) && payload.count > 0 ? payload.count : 0;
  const event = summary ? payload.latest : payload;
  const tag = 'opennvr-' + payload.kind;
  if (payload.kind === 'test') return {title:'OpenNVR', body:'Проверка уведомлений', tag};
  if (!event && summary) {
    // Older recorders sent counts without details.
    return {title:'OpenNVR', body:'Новые события в журнале' + (count ? ' · ' + count : ''), tag};
  }
  if (typeof event.kind !== 'string' || !Object.hasOwn(notificationLabels, event.kind)) return;
  const {camera, kind, name, start} = event;
  if (typeof camera !== 'string' || !/^[a-f0-9]{32}$/i.test(camera) ||
      !Number.isSafeInteger(start) || start <= 0 || start >= 1e14) return;
  const title = (typeof name === 'string' && name.trim()) || 'OpenNVR';
  const body = notificationLabels[kind] + ' · ' + notificationTime(start, payload.zone) +
    (count > 1 ? ' · ещё ' + (count - 1) : '');
  return {title, body, timestamp:start, tag:summary ? tag : tag + camera, data:{camera,start}};
}
