/* Synchronous FOUC-free theme initializer (CSP script-src 'self', W-5). */
(function () {
  var theme = null;
  try { theme = localStorage.getItem('arks-theme'); } catch (_) {}
  if (theme !== 'light' && theme !== 'dark') {
    theme = (window.matchMedia && window.matchMedia('(prefers-color-scheme: light)').matches)
      ? 'light'
      : 'dark';
  }
  document.documentElement.setAttribute('data-theme', theme);
})();
