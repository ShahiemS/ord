(function () {
  'use strict';
  const loader = document.currentScript;
  const id = loader.dataset.measurement;
  const cookie = loader.dataset.consent;
  const disable = 'ga-disable-' + id;
  let loaded = false;

  function granted(value) {
    return /^(1|true|yes|granted)$/i.test(String(value));
  }

  function stored() {
    try {
      return document.cookie.split(';').some(function (part) {
        const [name, value] = part.trim().split('=');
        return name === cookie && granted(decodeURIComponent(value || ''));
      });
    } catch {
      return false;
    }
  }

  function update(allowed) {
    window[disable] = !allowed;
    if (!allowed || loaded) return;
    loaded = true;
    window.dataLayer = window.dataLayer || [];
    window.gtag = window.gtag || function () { window.dataLayer.push(arguments); };
    window.gtag('js', new Date());
    window.gtag('config', id);
    const script = document.createElement('script');
    script.async = true;
    script.nonce = loader.nonce;
    script.src = 'https://www.googletagmanager.com/gtag/js?id=' + encodeURIComponent(id);
    document.head.appendChild(script);
  }

  update(!cookie || stored());
  if (cookie) {
    window.addEventListener('ord:consent', function (event) {
      const detail = event.detail || {};
      if (detail.cookies) {
        update(Object.prototype.hasOwnProperty.call(detail.cookies, cookie)
          ? granted(detail.cookies[cookie]) : stored());
      } else {
        update(detail.marketing === undefined ? stored() : granted(detail.marketing));
      }
    });
  }
})();
