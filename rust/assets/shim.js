// window.api bridge — embedded at the top of widget.html / dashboard.html /
// popover.html by scripts/embed-shim.cjs (edit this file, then re-run it).
// Same surface as Electron's preload.js, over wry IPC (window.ipc).
// Deliveries are buffered (latest) so pushes that race page load are not
// lost: the handler receives the newest value on registration.
(() => {
  const q = new URLSearchParams(location.search);
  document.documentElement.classList.add(q.get('theme') === 'light' ? 'light' : 'dark');
  window.__setTheme = (mode) => {
    const r = document.documentElement.classList;
    r.remove('light', 'dark');
    r.add(mode === 'light' ? 'light' : 'dark');
    if (window.__paintThemeToggle) window.__paintThemeToggle();
  };
  const handlers = {};
  const latest = {};
  const pending = new Map();
  let seq = 0;
  const send = (msg) => window.ipc.postMessage(JSON.stringify(msg));
  const call = (method, payload) =>
    new Promise((resolve) => {
      const id = ++seq;
      pending.set(id, resolve);
      send({ kind: 'call', id, method, payload: payload ?? null });
    });
  window.__deliver = (channel, data) => {
    if (channel === 'resolve') {
      const r = pending.get(data.id);
      if (r) { pending.delete(data.id); r(data.value); }
      return;
    }
    latest[channel] = data;
    if (handlers[channel]) handlers[channel](data);
  };
  const on = (name) => (cb) => {
    handlers[name] = cb;
    if (name in latest) cb(latest[name]);
  };
  window.api = {
    onSample: on('sample'),
    onPaused: on('paused'),
    onUsage: on('usage'),
    onPopover: on('popover'),
    onWidget: on('widget'),
    onSettings: on('settings'),
    openDashboard: () => send({ kind: 'event', name: 'open-dashboard' }),
    requestUsage: (options) => send({ kind: 'event', name: 'request-usage', payload: options || {} }),
    hoverStart: () => send({ kind: 'event', name: 'widget-hover-start' }),
    hoverEnd: () => send({ kind: 'event', name: 'widget-hover-end' }),
    setTheme: (theme) => send({ kind: 'event', name: 'set-theme', payload: theme }),
    widgetContext: () => send({ kind: 'event', name: 'widget-context' }),
    getSettings: () => call('get-settings'),
    updateSettings: (patch) => call('update-settings', patch),
    appDays: (payload) => call('app-days', payload),
  };
})();
