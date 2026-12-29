(function () {
  'use strict';

  var banner = document.getElementById('ordc-banner');
  if (!banner) return;
  var cfg = JSON.parse(banner.getAttribute('data-ordc-config'));
  var reopen = document.getElementById('ordc-reopen');

  // Individual CSSOM properties work under style-src 'self'; inline styles do not.
  banner.style.setProperty('--ordc-accent', cfg.accent);
  if (reopen) reopen.style.setProperty('--ordc-accent', cfg.accent);

  function get(name) {
    var parts = document.cookie.split(';');
    for (var i = 0; i < parts.length; i++) {
      var part = parts[i].trim();
      var eq = part.indexOf('=');
      if (eq < 0 || part.slice(0, eq) !== name) continue;
      try { return decodeURIComponent(part.slice(eq + 1)); }
      catch (error) { return null; }
    }
    return null;
  }

  function set(name, value) {
    document.cookie = name + '=' + encodeURIComponent(value)
      + ';max-age=' + ((cfg.days || 365) * 86400) + ';path=/;samesite=lax';
  }

  function state() {
    return { a: get(cfg.analytics) === '1', m: get(cfg.marketing) === '1' };
  }

  function broadcast() {
    var choice = state();
    var cookies = {};
    cookies[cfg.analytics] = choice.a;
    cookies[cfg.marketing] = choice.m;
    window.dispatchEvent(new CustomEvent('ord:consent', {
      detail: { analytics: choice.a, marketing: choice.m, cookies: cookies },
    }));
  }

  function show() {
    banner.hidden = false;
    if (reopen) reopen.hidden = true;
  }

  function hide() {
    banner.hidden = true;
    if (reopen) reopen.hidden = false;
  }

  function save(analytics, marketing) {
    set('ord_consent', '1');
    set(cfg.analytics, analytics ? '1' : '0');
    set(cfg.marketing, marketing ? '1' : '0');
    broadcast();
    hide();
  }

  var tabs = [
    ['ordc-t-cookies', 'ordc-p-cookies'],
    ['ordc-t-uitleg', 'ordc-p-uitleg'],
    ['ordc-t-over', 'ordc-p-over'],
  ];
  tabs.forEach(function (tab) {
    document.getElementById(tab[0]).addEventListener('click', function () {
      tabs.forEach(function (other) {
        var selected = other[0] === tab[0];
        document.getElementById(other[0]).setAttribute('aria-selected', selected);
        document.getElementById(other[1]).hidden = !selected;
      });
    });
  });

  document.getElementById('ordc-save').addEventListener('click', function () {
    save(document.getElementById('ordc-analytics').checked,
      document.getElementById('ordc-marketing').checked);
  });
  document.getElementById('ordc-all').addEventListener('click', function () {
    save(true, true);
  });
  window.ordConsent = {
    open: function () {
      var choice = state();
      document.getElementById('ordc-analytics').checked = choice.a;
      document.getElementById('ordc-marketing').checked = choice.m;
      show();
    },
    state: state,
  };
  if (reopen) reopen.addEventListener('click', window.ordConsent.open);
  if (get('ord_consent') === '1') {
    hide();
    broadcast();
  } else {
    show();
  }
})();
