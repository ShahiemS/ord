(() => {
  'use strict';
  const dataLayer = window.dataLayer = window.dataLayer || [];
  const text = el => (el ? el.textContent : '').replace(/\s+/g, ' ').trim().slice(0, 150);
  const company = () => document.querySelector('[data-track-view="company"]')?.dataset.slug;

  function track(event, props = {}) {
    const params = { page_path: location.pathname };
    for (const [key, value] of Object.entries(props)) {
      if (value === undefined || value === null || value === '') continue;
      params[key] = typeof value === 'string' ? value.slice(0, 150) : value;
    }
    dataLayer.push({ event, ...params });
    try { if (typeof window.gtag === 'function') window.gtag('event', event, params); } catch {}
    try { if (typeof window.plausible === 'function') window.plausible(event, { props: params }); } catch {}
    try { window.umami?.track?.(event, params); } catch {}
    try { window._paq?.push(['trackEvent', params.event_category || 'site', event, params.item_name || params.promotion_name || params.link_text || '']); } catch {}
  }
  window.ordTrack = track;

  function listName(el) {
    const scope = el.closest('section, aside, nav, details');
    if (!scope) return undefined;
    const labelled = scope.getAttribute('aria-labelledby');
    if (labelled && document.getElementById(labelled)) return text(document.getElementById(labelled));
    return scope.getAttribute('aria-label') || text(scope.querySelector('h1, h2')) || undefined;
  }

  document.addEventListener('click', e => {
    if (e.defaultPrevented) return;
    const tagged = e.target.closest('[data-track]');
    if (tagged) {
      const params = { link_text: text(tagged), company: company() };
      if (tagged.dataset.entry) params.item_id = tagged.dataset.entry;
      for (const [key, value] of Object.entries(tagged.dataset)) {
        if (key.startsWith('track') && key !== 'track' && key !== 'trackView') {
          params[key[5].toLowerCase() + key.slice(6)] = value;
        }
      }
      if (tagged.dataset.track === 'select_promotion') {
        params.promotion_name = text(tagged.querySelector('.card-title, h2, h3')) || params.link_text;
      }
      track(tagged.dataset.track || 'cta_click', params);
      return;
    }
    const menuBtn = e.target.closest('[data-menu]');
    if (menuBtn) {
      requestAnimationFrame(() => track('menu_toggle', { menu: 'mobiel', expanded: menuBtn.getAttribute('aria-expanded') === 'true' }));
      return;
    }
    const a = e.target.closest('a[href]');
    if (!a) return;
    const href = a.getAttribute('href') || '';
    if (href.startsWith('tel:')) return track('contact_phone', { link_url: href, link_text: text(a), company: company() });
    if (href.startsWith('mailto:')) return track('contact_email', { link_url: href, link_text: text(a), company: company() });
    if (a.hostname.startsWith('maps.google.') || a.hostname === 'maps.app.goo.gl') {
      return track('get_directions', { link_url: href, link_text: text(a), company: company() });
    }
    if (a.matches('.ad-suggestion-company, .ad-suggestion-all')) {
      return track('select_suggestion', {
        suggestion: text(a),
        all_results: a.classList.contains('ad-suggestion-all'),
        search_term: a.closest('form')?.querySelector('input[type="search"]')?.value.trim()
      });
    }
    if (a.closest('#results-pagination')) {
      return track('pagination', { direction: a.rel || 'page', page: text(a), list: listName(a) });
    }
    if (a.matches('.menu-item') || a.closest('.aside-filters')) {
      const menu = a.closest('#header-menu') ? 'Mobiel menu'
        : text(a.closest('.aside-filters')?.querySelector('h3')) || listName(a);
      return track('filter_select', { value: text(a), menu });
    }
    const item = a.dataset.entry !== undefined ? a : a.closest('[data-entry]');
    if (item) {
      const card = item.closest('article') || item;
      const index = card.parentElement ? [...card.parentElement.children].indexOf(card) + 1 : undefined;
      return track('select_item', {
        item_id: item.dataset.entry,
        item_name: text(item.querySelector('.card-title, h2, h3')) || text(item),
        item_list_name: listName(item),
        index
      });
    }
    if (a.hostname && a.hostname !== location.hostname) {
      return track('outbound_click', { link_domain: a.hostname, link_text: text(a), company: company() });
    }
  });

  document.addEventListener('submit', e => {
    const form = e.target;
    if (form.hasAttribute('data-demo')) return;
    const searchInput = form.querySelector('input[type="search"]');
    if (searchInput || form.getAttribute('role') === 'search') {
      track('search', { search_term: searchInput?.value.trim() });
    } else {
      track('form_submit', { form_id: form.id || undefined, form_name: form.name || listName(form) });
    }
  });

  document.querySelectorAll('.category-strip details').forEach(d =>
    d.addEventListener('toggle', () => {
      if (d.open) track('menu_open', { menu: d.querySelector('nav')?.getAttribute('aria-label') || text(d.querySelector('summary')) });
    }));
  const filters = document.querySelector('.aside-filters');
  filters?.addEventListener('toggle', () => track('filters_toggle', { open: filters.open }));
  document.querySelectorAll('.faq-item').forEach(d =>
    d.addEventListener('toggle', () => {
      if (d.open) track('faq_open', { question: text(d.querySelector('summary')) });
    }));
  document.getElementById('sort-results')?.addEventListener('change', e =>
    track('sort_results', { sort_by: text(e.target.selectedOptions[0]) }));
  document.querySelectorAll('[data-slider-prev], [data-slider-next]').forEach(b =>
    b.addEventListener('click', () => track('slider_navigate', {
      direction: b.hasAttribute('data-slider-next') ? 'next' : 'prev',
      list: listName(b)
    })));

  const viewed = document.querySelector('[data-track-view]');
  if (viewed) {
    track('view_item', {
      item_type: viewed.dataset.trackView,
      item_id: viewed.dataset.slug || document.querySelector('article[data-slug]')?.dataset.slug,
      item_name: text(document.querySelector('#page-title, #entry-title, h1'))
    });
  }
  const resultsSection = document.getElementById('company-search');
  if (resultsSection) {
    const empty = !!document.getElementById('results-empty');
    const total = parseInt(resultsSection.dataset.resultsTotal, 10);
    track('view_search_results', {
      search_term: resultsSection.dataset.searchTerm,
      results: empty ? 0 : (Number.isFinite(total) ? total : undefined)
    });
  }
  if (document.body.dataset.pageStatus === '404') {
    track('page_not_found', { page: location.pathname + location.search });
  }

  const marks = [25, 50, 75, 100];
  const seen = new Set();
  const onScroll = () => {
    const el = document.documentElement;
    const max = el.scrollHeight - el.clientHeight;
    if (max <= 0) return;
    const pct = (el.scrollTop / max) * 100;
    for (const m of marks) {
      if (pct >= m && !seen.has(m)) {
        seen.add(m);
        track('scroll_depth', { percent: m });
      }
    }
  };
  addEventListener('scroll', onScroll, { passive: true });
  onScroll();
})();
