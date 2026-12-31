(() => {
  function enableMediaControls() {
    document.querySelectorAll('[data-media-dialog]').forEach((dialog) => {
      if (dialog.dataset.mediaBound || typeof dialog.showModal !== 'function') return;
      dialog.dataset.mediaBound = 'true';
      dialog.addEventListener('click', (event) => {
        if (event.target !== dialog) return;
        const bounds = dialog.getBoundingClientRect();
        if (event.clientX < bounds.left || event.clientX > bounds.right || event.clientY < bounds.top || event.clientY > bounds.bottom) dialog.close();
      });
      if (dialog.open) {
        dialog.close();
        dialog.showModal();
      }
    });
    document.querySelectorAll('[data-media-url]').forEach((input) => {
      input.value = new URL(input.dataset.mediaUrl, window.location.origin).href;
    });
    document.querySelectorAll('[data-media-upload]').forEach((form) => {
      if (form.dataset.mediaBound) return;
      form.dataset.mediaBound = 'true';
      const zone = form.querySelector('[data-media-dropzone]');
      const input = form.querySelector('[data-media-file]');
      const status = form.querySelector('[data-media-file-status]');
      const submit = form.querySelector('button[type="submit"]');
      const submitLabel = submit.querySelector('[data-upload-label]');
      const submitText = submitLabel.textContent;
      const maxFiles = Number(form.dataset.maxFiles) || 20;
      const maxBytes = Number(form.dataset.maxBytes) || 50 * 1024 * 1024;
      const preview = form.querySelector('[data-media-preview]');
      let previewUrls = [];
      const clearPreview = () => {
        preview.hidden = true;
        preview.replaceChildren();
        previewUrls.forEach((url) => URL.revokeObjectURL(url));
        previewUrls = [];
      };
      let depth = 0;
      const showFile = () => {
        clearPreview();
        const files = [...input.files];
        const error = files.length > maxFiles ? (maxFiles === 1 ? 'Choose one image at a time.' : `Choose up to ${maxFiles} files at a time.`)
          : files.some((file) => file.size > 10 * 1024 * 1024) ? 'Each file must be 10 MB or smaller.'
          : files.reduce((total, file) => total + file.size, 0) > maxBytes ? `Choose up to ${maxBytes / (1024 * 1024)} MB per upload.` : '';
        input.setCustomValidity(error);
        status.textContent = error || (files.length > 1 ? `${files.length} files selected.` : files.length ? `Selected: ${files[0].name}` : '');
        if (error) return;
        files.forEach((file) => {
          const card = document.createElement('figure');
          card.className = 'min-w-0 rounded-lg border border-slate-200 bg-slate-50 p-2';
          if (['image/png', 'image/jpeg', 'image/webp', 'image/gif'].includes(file.type)) {
            const image = document.createElement('img');
            const url = URL.createObjectURL(file);
            previewUrls.push(url);
            image.src = url;
            image.alt = `Preview of ${file.name}`;
            image.className = 'h-28 w-full rounded object-contain';
            image.dataset.mediaPreviewImage = '';
            image.addEventListener('error', () => { image.hidden = true; });
            card.append(image);
          } else {
            const icon = document.createElement('span');
            icon.className = 'grid h-28 place-items-center rounded bg-brand/10 text-sm font-semibold text-brand';
            icon.textContent = 'File';
            card.append(icon);
          }
          const caption = document.createElement('figcaption');
          caption.className = 'mt-2 truncate text-center text-xs text-slate-500';
          caption.textContent = file.name;
          caption.title = file.name;
          card.append(caption);
          preview.append(card);
        });
        if (files.length) {
          preview.hidden = false;
        }
      };
      window.addEventListener('pagehide', clearPreview);
      form.addEventListener('reset', clearPreview);
      input.addEventListener('change', showFile);
      zone.addEventListener('dragenter', (event) => {
        event.preventDefault();
        depth += 1;
        zone.dataset.dragging = 'true';
      });
      zone.addEventListener('dragover', (event) => {
        event.preventDefault();
        if (event.dataTransfer) event.dataTransfer.dropEffect = 'copy';
      });
      zone.addEventListener('dragleave', (event) => {
        event.preventDefault();
        depth = Math.max(0, depth - 1);
        if (!depth) zone.dataset.dragging = 'false';
      });
      zone.addEventListener('drop', (event) => {
        event.preventDefault();
        depth = 0;
        zone.dataset.dragging = 'false';
        if (!event.dataTransfer?.files.length) return;
        try {
          // Keep native multipart submission working for dropped files too.
          const selection = new DataTransfer();
          [...event.dataTransfer.files].forEach((file) => selection.items.add(file));
          input.files = selection.files;
          showFile();
        } catch {
          status.textContent = 'Use browse files to attach this file in your browser.';
        }
      });
      form.addEventListener('submit', () => {
        submit.disabled = true;
        submitLabel.textContent = form.hasAttribute('data-media-replace') ? 'Replacing...' : 'Uploading...';
      });
      window.addEventListener('pageshow', () => {
        submit.disabled = false;
        submitLabel.textContent = submitText;
        showFile();
      });
    });
  }

  document.addEventListener('click', async (event) => {
    const opener = event.target.closest('[data-open-media-upload]');
    if (opener) {
      const dialog = document.getElementById(opener.getAttribute('aria-controls'));
      if (dialog && typeof dialog.showModal === 'function') {
        event.preventDefault();
        if (!dialog.open) dialog.showModal();
      }
      return;
    }
    const button = event.target.closest('[data-copy-media-url]');
    if (!button) return;
    const input = document.getElementById(button.getAttribute('aria-controls'));
    if (!input) return;
    const status = button.parentElement.querySelector('[data-copy-status]');
    input.focus();
    input.select();
    try {
      if (!navigator.clipboard?.writeText) throw new Error('Clipboard unavailable');
      await navigator.clipboard.writeText(input.value);
      status.textContent = 'Media URL copied.';
    } catch {
      status.textContent = 'Copy the highlighted URL to your clipboard.';
    }
  });

  enableMediaControls();
  document.addEventListener('htmx:afterSwap', enableMediaControls);

  const bulk = document.querySelector('[data-media-bulk]');
  if (bulk) {
    const form = bulk.closest('form');
    const all = bulk.querySelector('[data-media-select-all]');
    const button = bulk.querySelector('[data-media-bulk-delete], [data-media-alt]');
    const avif = bulk.querySelector('[data-media-avif]');
    const count = bulk.querySelector('[data-media-bulk-count]');
    if (button.hasAttribute('data-media-alt')) {
      form.addEventListener('submit', () => {
        button.disabled = true;
        button.textContent = 'Generating alt text…';
        form.setAttribute('aria-busy', 'true');
      });
      window.addEventListener('pageshow', () => {
        button.textContent = 'Generate with Ord AI';
        form.removeAttribute('aria-busy');
        update();
      });
    }
    const boxes = () => [...form.querySelectorAll('[data-media-check]')];
    const update = () => {
      const checked = boxes().filter((box) => box.checked);
      button.disabled = !checked.length || form.hasAttribute('aria-busy');
      if (avif) avif.disabled = !checked.some((box) => box.dataset.avifId) || form.hasAttribute('aria-busy');
      count.textContent = checked.length ? `${checked.length} selected` : '';
      all.checked = checked.length > 0 && checked.length === boxes().length;
    };
    avif?.addEventListener('click', async () => {
      const selected = boxes().filter((box) => box.checked);
      const ids = selected.map((box) => box.dataset.avifId).filter(Boolean);
      if (!ids.length || !window.confirm('Replace selected still JPEG, PNG and WebP images with compressed AVIF files? Existing links and alt text will keep working. Animations and other files are skipped. This cannot be undone.')) return;
      const body = new URLSearchParams({
        csrf: form.elements.csrf.value,
        workspace_id: form.elements.workspace_id.value,
      });
      form.setAttribute('aria-busy', 'true');
      all.disabled = button.disabled = avif.disabled = true;
      boxes().forEach((box) => { box.disabled = true; });
      let converted = 0;
      let failed = 0;
      for (const [index, id] of ids.entries()) {
        count.textContent = `Converting ${index + 1} of ${ids.length}…`;
        try {
          const response = await fetch(`/ord-manage/media/${id}/avif`, {
            method: 'POST', body, headers: { Accept: 'application/json' }, redirect: 'error',
          });
          if (!response.ok) throw new Error('Conversion failed');
          if ((await response.json()).converted) converted++;
        } catch {
          failed++;
        }
      }
      const url = new URL('/ord-manage/media', location.origin);
      const current = new URLSearchParams(location.search);
      for (const key of ['page', 'filter']) {
        if (current.has(key)) url.searchParams.set(key, current.get(key));
      }
      url.searchParams.set('converted', converted);
      url.searchParams.set('failed', failed);
      url.searchParams.set('skipped', selected.length - converted - failed);
      location.replace(url);
    });
    all.addEventListener('change', () => {
      boxes().forEach((box) => {
        box.checked = all.checked;
      });
      update();
    });
    form.addEventListener('change', (event) => {
      if (event.target.matches('[data-media-check]')) update();
    });
    update();
  }
})();
