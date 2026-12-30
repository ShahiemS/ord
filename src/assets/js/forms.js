(() => {
  // One API loader per page. Each attempt gets its own short-lived token.
  let api;
  function loadRecaptcha(key) {
    if (!api) {
      api = new Promise((resolve, reject) => {
        const script = document.createElement('script');
        const fail = () => {
          clearTimeout(timer);
          script.remove();
          api = undefined;
          reject(new Error('Could not load reCAPTCHA. Please try again.'));
        };
        const timer = setTimeout(fail, 10000);
        script.src = 'https://www.google.com/recaptcha/api.js?render=' + encodeURIComponent(key);
        script.async = true;
        script.onerror = fail;
        script.onload = () => {
          if (!window.grecaptcha?.ready) { fail(); return; }
          window.grecaptcha.ready(() => {
            clearTimeout(timer);
            resolve(window.grecaptcha);
          });
        };
        document.head.append(script);
      });
    }
    return api;
  }

  async function recaptchaToken(key, action) {
    let timer;
    try {
      const client = await loadRecaptcha(key);
      const token = await Promise.race([
        client.execute(key, { action }),
        new Promise((_, reject) => { timer = setTimeout(reject, 10000); }),
      ]);
      if (!token) throw new Error();
      return token;
    } catch {
      throw new Error('Could not verify reCAPTCHA. Check your connection and try again.');
    } finally {
      clearTimeout(timer);
    }
  }

  function groups(form) {
    form.querySelectorAll('fieldset').forEach(group => {
      const inputs = [...group.querySelectorAll('[data-required-group]')];
      if (inputs.length) inputs[0].setCustomValidity(inputs.some(input => input.checked) ? '' : 'Choose at least one option.');
    });
  }
  document.addEventListener('change', event => {
    const form = event.target.closest('[data-ord-form]');
    if (form) groups(form);
  });
  document.addEventListener('click', event => {
    const button = event.target.closest('[data-ord-form] button[type="submit"]');
    if (button) groups(button.form);
  });
  document.addEventListener('submit', async event => {
    const form = event.target.closest('[data-ord-form]');
    if (!form) return;
    event.preventDefault();
    groups(form);
    if (!form.reportValidity() || form.getAttribute('aria-busy') === 'true') return;
    const button = form.querySelector('[type="submit"]');
    const status = form.querySelector('.ord-form-status');
    form.setAttribute('aria-busy', 'true');
    button.disabled = true;
    try {
      const body = new URLSearchParams(new FormData(form));
      const key = form.dataset.recaptchaKey;
      if (key) {
        status.textContent = 'Verifying…';
        body.set('_recaptcha', await recaptchaToken(key, form.dataset.recaptchaAction));
        status.textContent = '';
      }
      const response = await fetch(form.action, {
        method: 'POST', credentials: 'same-origin',
        headers: { Accept: 'application/json' },
        body,
      });
      if (!(response.headers.get('content-type') || '').includes('application/json')) {
        throw new Error(response.status === 429
          ? 'Too many requests. Please try again later.'
          : 'The form expired or could not be submitted. Reload the page and try again.');
      }
      const result = await response.json();
      if (result.ok) {
        if (result.redirect) { window.location.assign(result.redirect); return; }
        const message = document.createElement('p');
        message.className = 'ord-form-success';
        message.setAttribute('role', 'status');
        message.tabIndex = -1;
        message.textContent = result.message;
        form.replaceWith(message);
        message.focus();
      } else if (result.html) {
        const wrapper = document.createElement('div');
        wrapper.innerHTML = result.html;
        const replacement = wrapper.querySelector('form');
        form.replaceWith(replacement);
        const focus = replacement.querySelector('[aria-invalid="true"]') || replacement.querySelector('.ord-form-status');
        focus.tabIndex = -1;
        focus.focus();
      } else throw new Error(result.message || 'Unable to submit this form.');
    } catch (error) {
      status.textContent = error.message;
      status.setAttribute('role', 'alert');
    } finally {
      form.removeAttribute('aria-busy');
      button.disabled = false;
    }
  });
  document.querySelectorAll('[data-ord-form]').forEach(groups);
})();
