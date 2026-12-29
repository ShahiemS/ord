(() => {
  let catalog;
  const rootAttributes = {
    xmlns: 'http://www.w3.org/2000/svg', viewBox: '0 0 24 24', width: '24', height: '24',
    fill: 'none', stroke: 'currentColor', 'stroke-width': '1.5',
    'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true',
  };
  const label = name => name.replace(/Icon$/, '').replace(/([a-z0-9])([A-Z])/g, '$1 $2')
    .replace(/([A-Z])([A-Z][a-z])/g, '$1 $2');
  function svg(body) {
    const icon = document.createElementNS(rootAttributes.xmlns, 'svg');
    Object.entries(rootAttributes).forEach(([key, value]) => icon.setAttribute(key, value));
    // Only static, allowlisted SVG shapes from the bundled catalog are used.
    icon.innerHTML = body;
    return icon;
  }
  document.querySelectorAll('[data-icon-picker]').forEach(picker => {
    if (picker.dataset.ready) return;
    picker.dataset.ready = 'true';
    const dialog = picker.querySelector('dialog');
    const input = picker.querySelector('[name="icon"]');
    const preview = picker.querySelector('[data-icon-preview]');
    const current = picker.querySelector('[data-icon-label]');
    current.textContent = input.value ? label(input.value) : 'Default icon';
    const open = picker.querySelector('[data-icon-open]');
    const search = picker.querySelector('[data-icon-search]');
    const status = picker.querySelector('[data-icon-status]');
    const grid = picker.querySelector('[data-icon-grid]');
    const more = picker.querySelector('[data-icon-more]');
    let icons = null, matches = [], shown = 0, timer;
    function choose(name) {
      input.value = name;
      current.textContent = name ? label(name) : 'Default icon';
      if (icons) preview.replaceChildren(svg(icons[name || 'Layers01Icon']));
      else if (!name) {
        preview.replaceChildren(picker.querySelector('[data-icon-default]').content.cloneNode(true));
      }
      input.dispatchEvent(new Event('change', {bubbles: true}));
      dialog.close();
      open.focus();
    }
    async function load() {
      if (!catalog) catalog = fetch('/assets/hugeicons.json', {credentials: 'same-origin'})
        .then(response => { if (!response.ok) throw new Error('Unable to load icons.'); return response.json(); })
        .catch(error => { catalog = null; throw error; });
      icons = await catalog;
    }
    function append() {
      const fragment = document.createDocumentFragment();
      matches.slice(shown, shown + 96).forEach(name => {
        const button = document.createElement('button');
        button.type = 'button';
        button.className = 'collection-icon-option';
        button.title = label(name);
        button.setAttribute('aria-label', label(name));
        button.setAttribute('aria-pressed', String(input.value === name));
        button.append(svg(icons[name]));
        const text = document.createElement('span');
        text.textContent = label(name);
        button.append(text);
        button.addEventListener('click', () => choose(name));
        fragment.append(button);
      });
      shown = Math.min(shown + 96, matches.length);
      grid.append(fragment);
      more.hidden = shown >= matches.length;
      status.textContent = `${matches.length} icons found. Showing ${shown}.`;
    }
    function filter() {
      if (!icons) return;
      const terms = search.value.toLowerCase().trim().split(/\s+/).filter(Boolean);
      matches = Object.keys(icons).filter(name => {
        const text = `${label(name)} ${name}`.toLowerCase();
        return terms.every(term => text.includes(term));
      });
      shown = 0;
      grid.replaceChildren();
      append();
    }
    open.addEventListener('click', async () => {
      dialog.showModal();
      search.focus();
      status.textContent = 'Loading Hugeicons...';
      try { await load(); filter(); }
      catch { status.textContent = 'Unable to load icons. Close and reopen to try again. Your saved choice has not changed.'; }
    });
    picker.querySelector('[data-icon-close]').addEventListener('click', () => dialog.close());
    picker.querySelector('[data-icon-reset]').addEventListener('click', () => choose(''));
    dialog.addEventListener('close', () => open.focus());
    // Do not let Enter in search submit the surrounding collection settings.
    search.addEventListener('keydown', event => { if (event.key === 'Enter') event.preventDefault(); });
    search.addEventListener('input', () => { clearTimeout(timer); timer = setTimeout(filter, 100); });
    more.addEventListener('click', append);
  });
})();
