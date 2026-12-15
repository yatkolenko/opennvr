// Cache only the public shell, never API replies, footage or snapshots.
const scope = self.registration.scope;
const prefix = 'opennvr-' + scope + '-';
const cache = prefix + '2';
const shell = ['./','./app.js','./live.js','./archive.js','./style.css','./icon.svg','./manifest.webmanifest']
  .map(path => new URL(path, scope).href);

self.addEventListener('install', event => {
  event.waitUntil(caches.open(cache).then(store => store.addAll(shell)));
});
self.addEventListener('activate', event => {
  event.waitUntil((async () => {
    for (const key of await caches.keys()) {
      if (key.startsWith(prefix) && key !== cache) await caches.delete(key);
    }
    await self.clients.claim();
  })());
});
self.addEventListener('fetch', event => {
  const request = event.request;
  const url = new URL(request.url);
  // A navigation can carry the panel's view fragment, including camera IDs.
  // Cache only the fixed public URL, regardless of the selected view.
  url.hash = '';
  if (url.href === new URL('index.html', scope).href) url.href = scope;
  if (request.method !== 'GET' || !shell.includes(url.href)) return;
  event.respondWith((async () => {
    const store = await caches.open(cache);
    try {
      const response = await fetch(request);
      if (response.ok && !response.redirected) await store.put(url.href,response.clone());
      if (response.status < 500) return response;
    } catch { /* Use the last known public shell while disconnected. */ }
    return await store.match(url.href) || Response.error();
  })());
});
self.addEventListener('notificationclick', event => {
  event.notification.close();
  const data = event.notification.data;
  const url = new URL(scope);
  url.hash = data ? 'events?' + new URLSearchParams({camera:data.camera, at:data.start}) : 'alerts';
  event.waitUntil((async () => {
    const windows = await self.clients.matchAll({type:'window'});
    const existing = windows.find(client => client.url.startsWith(scope));
    if (existing) {
      await existing.navigate(url.href);
      await existing.focus();
    } else await self.clients.openWindow(url.href);
  })());
});

self.addEventListener('push', event => {
  const labels = {
    motion:'Движение', offline:'Нет связи', online:'Связь восстановлена',
    auth:'Отказ в доступе', stalled:'Кадр застыл', storage:'Ошибка записи',
    summary:'Новые события в журнале', test:'Проверка уведомлений',
  };
  let payload;
  try { payload = event.data?.json(); } catch { return; }
  if (!payload || !Object.hasOwn(labels,payload.kind)) return;
  const {kind,camera,start} = payload;
  const data = typeof camera === 'string' && Number.isFinite(start) ? {camera,start} : null;
  const count = kind === 'summary' && Number.isSafeInteger(payload.count) ? ' · ' + payload.count : '';
  event.waitUntil(self.registration.showNotification('OpenNVR', {
    body:labels[kind] + count, icon:new URL('icon.svg',scope).href,
    tag:'opennvr-' + kind + (data?.camera || ''), data,
  }));
});
