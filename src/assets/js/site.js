(() => {
  function enablePasswordToggles() {
    document.querySelectorAll('[data-password-toggle]').forEach((button) => {
      button.hidden = false;
    });
  }

  document.addEventListener('click', (event) => {
    const button = event.target.closest('[data-password-toggle]');
    if (!button) return;
    const input = document.getElementById(button.getAttribute('aria-controls'));
    if (!input || !['password', 'text'].includes(input.type)) return;
    const visible = input.type === 'password';
    input.type = visible ? 'text' : 'password';
    const label = visible ? 'Hide password' : 'Show password';
    button.setAttribute('aria-pressed', String(visible));
    button.setAttribute('aria-label', label);
    button.title = label;
  });

  document.addEventListener('click', (event) => {
    const toggle = event.target.closest('[data-plugin-toggle]');
    if (!toggle) return;
    const items = document.getElementById(toggle.getAttribute('aria-controls'));
    if (!items) return;
    const open = items.hidden;
    items.hidden = !open;
    toggle.setAttribute('aria-expanded', String(open));
  });

  document.addEventListener('submit', (event) => {
    const form = event.target.closest('[data-ai-generate]');
    if (!form || event.defaultPrevented) return;
    if (form.dataset.aiBusy === 'true') {
      event.preventDefault();
      return;
    }
    form.dataset.aiBusy = 'true';
    form.setAttribute('aria-busy', 'true');
    const button = form.querySelector('button[type="submit"]');
    button.dataset.idleLabel = button.textContent;
    button.disabled = true;
    button.textContent = 'Working…';
    const status = form.querySelector('[data-ai-status]');
    status.hidden = false;
    status.textContent = form.elements.mode.value === 'research'
      ? 'Researching public sources, mapping collection fields and checking websites. This may take several minutes. Keep this page open; nothing is saved automatically.'
      : 'Preparing your content preview. Keep this page open; nothing is saved automatically.';
  });

  window.addEventListener('pageshow', () => {
    document.querySelectorAll('[data-ai-generate][data-ai-busy="true"]').forEach((form) => {
      delete form.dataset.aiBusy;
      form.removeAttribute('aria-busy');
      const button = form.querySelector('button[type="submit"]');
      button.disabled = false;
      button.textContent = button.dataset.idleLabel;
      form.querySelector('[data-ai-status]').hidden = true;
    });
  });

  document.querySelectorAll('[data-import-logo]').forEach(image => {
    const hideFailedLogo = () => { image.hidden = true; };
    image.addEventListener('error', hideFailedLogo);
    if (image.complete && image.naturalWidth === 0) hideFailedLogo();
  });

  if (document.querySelector('[data-business-import-pending]')) {
    window.setTimeout(() => window.location.reload(), 4000);
  }

  const sidebar = document.getElementById('dashboard-sidebar');
  const sidebarToggle = document.querySelector('[data-sidebar-toggle]');
  const backdrop = document.querySelector('.sidebar-backdrop');
  const content = document.querySelector('.workspace-content');
  const mobile = window.matchMedia('(max-width: 850px)');

  function setSidebar(open) {
    if (!sidebar || !sidebarToggle) return;
    document.body.dataset.sidebarOpen = String(open);
    sidebarToggle.setAttribute('aria-expanded', String(open));
    backdrop.hidden = !open;
    content.inert = open;
    if (open) sidebar.querySelector('[data-sidebar-close]').focus();
    else if (mobile.matches) sidebarToggle.focus();
  }

  if (sidebarToggle) {
    sidebarToggle.hidden = false;
    sidebarToggle.addEventListener('click', () => setSidebar(document.body.dataset.sidebarOpen !== 'true'));
    document.querySelectorAll('[data-sidebar-close]').forEach((button) => {
      button.addEventListener('click', () => setSidebar(false));
    });
    sidebar.querySelectorAll('a').forEach((link) => {
      link.addEventListener('click', () => { if (mobile.matches) setSidebar(false); });
    });
    document.addEventListener('keydown', (event) => {
      if (document.body.dataset.sidebarOpen !== 'true') return;
      if (event.key === 'Escape') setSidebar(false);
      if (event.key !== 'Tab') return;
      const controls = [...sidebar.querySelectorAll('a[href], button:not(:disabled)')];
      const first = controls[0];
      const last = controls[controls.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    });
    mobile.addEventListener('change', () => setSidebar(false));
  }

  document.addEventListener('toggle', (event) => {
    if (event.target.id !== 'permalink-editor' || !event.target.open) return;
    const input = event.target.querySelector('input[name="slug"]');
    if (input) {
      input.focus();
      input.select();
    }
  }, true);

  document.addEventListener('invalid', (event) => {
    const details = event.target.closest('details');
    if (details) details.open = true;
  }, true);

  enablePasswordToggles();
  document.addEventListener('htmx:afterSwap', enablePasswordToggles);
})();
