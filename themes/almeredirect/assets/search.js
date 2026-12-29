(() => {
  for (const input of document.querySelectorAll('#home-search, #search-query')) {
    const form = input.form;
    if (!form) continue;

    const panel = document.createElement('div');
    panel.className = 'ad-suggestions';
    panel.hidden = true;
    const list = document.createElement('div');
    list.id = input.id + '-options';
    list.setAttribute('role', 'listbox');
    list.setAttribute('aria-label', 'Zoeksuggesties');
    const status = document.createElement('span');
    status.className = 'sr-only';
    status.setAttribute('role', 'status');
    panel.append(list);
    form.append(panel, status);
    form.classList.add('ad-search-form');
    input.autocomplete = 'off';
    input.setAttribute('role', 'combobox');
    input.setAttribute('aria-autocomplete', 'list');
    input.setAttribute('aria-expanded', 'false');
    input.setAttribute('aria-controls', list.id);

    let timer, request;
    let selected = -1;

    function close() {
      clearTimeout(timer);
      request?.abort();
      panel.hidden = true;
      list.replaceChildren();
      status.textContent = '';
      selected = -1;
      input.removeAttribute('aria-activedescendant');
      input.setAttribute('aria-expanded', 'false');
    }

    function addOption(label, url, all = false) {
      const option = document.createElement('a');
      option.id = list.id + '-' + list.childElementCount;
      option.href = url;
      option.tabIndex = -1;
      option.setAttribute('role', 'option');
      option.setAttribute('aria-selected', 'false');
      option.className = all ? 'ad-suggestion-all' : 'ad-suggestion-company';
      option.textContent = label;
      list.append(option);
    }

    async function suggest(query) {
      const url = new URL(form.action);
      url.searchParams.set('q', query);
      url.searchParams.set('ord_suggest', '1');
      request = new AbortController();
      const {signal} = request;
      try {
        const response = await fetch(url, {signal, headers: {Accept: 'application/json'}});
        if (!response.ok || !response.headers.get('content-type')?.includes('application/json')) return;
        const items = await response.json();
        if (signal.aborted || document.activeElement !== input || !Array.isArray(items)) return;
        for (const item of items) {
          if (typeof item.title !== 'string' || typeof item.url !== 'string') continue;
          const link = new URL(item.url, location.origin);
          if (link.origin === location.origin) addOption(item.title, link.href);
        }
        const count = list.childElementCount;
        if (count) {
          status.textContent = count === 1 ? '1 zoeksuggestie' : count + ' zoeksuggesties';
          url.searchParams.delete('ord_suggest');
          addOption('Bekijk alle resultaten', url.href, true);
          input.setAttribute('aria-expanded', 'true');
        } else {
          status.textContent = 'Geen bedrijven gevonden';
          const empty = document.createElement('p');
          empty.textContent = status.textContent;
          list.append(empty);
        }
        panel.hidden = false;
        panel.scrollTop = 0;
      } catch {
        // Normal GET submission stays available if suggestions are unavailable.
        if (!signal.aborted) close();
      }
    }

    function schedule() {
      close();
      const query = input.value.trim();
      if (query.length >= 2) timer = setTimeout(() => suggest(query), 240);
    }

    input.addEventListener('input', event => event.isComposing ? close() : schedule());
    input.addEventListener('compositionend', schedule);
    input.addEventListener('keydown', event => {
      if (event.isComposing) return;
      if (event.key === 'Escape') {
        if (!panel.hidden) event.preventDefault();
        close();
        return;
      }
      const options = list.querySelectorAll('[role="option"]');
      if (!options.length) return;
      if (event.key === 'Enter' && selected >= 0) {
        event.preventDefault();
        options[selected].click();
      } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        event.preventDefault();
        options[selected]?.setAttribute('aria-selected', 'false');
        selected = event.key === 'ArrowDown' ? (selected + 1) % options.length
          : selected <= 0 ? options.length - 1 : selected - 1;
        const option = options[selected];
        option.setAttribute('aria-selected', 'true');
        input.setAttribute('aria-activedescendant', option.id);
        option.scrollIntoView({block: 'nearest'});
      }
    });
    // Keep focus on the combobox while clicking an option.
    panel.addEventListener('mousedown', event => event.preventDefault());
    form.addEventListener('focusout', event => {
      if (!form.contains(event.relatedTarget)) close();
    });
    document.addEventListener('pointerdown', event => {
      if (!form.contains(event.target)) close();
    });
    form.addEventListener('submit', close);
    window.addEventListener('pagehide', close);
  }
})();
