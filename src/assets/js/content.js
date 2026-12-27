(() => {
  const uploadForms = new WeakMap();
  const libraryPickers = new WeakMap();

  function validMediaUrl(url) {
    return typeof url === 'string' && /^\/uploads\/[a-f0-9]{64}\/[a-z0-9_.-]+$/i.test(url);
  }

  function thumbnailUrl(url) {
    return validMediaUrl(url) && /\.(png|jpe?g|webp|gif)$/i.test(url)
      ? `/uploads/${url.split('/')[2]}/thumbnail` : '';
  }

  async function mediaResponse(response) {
    if (response.redirected) throw new Error('Refresh the page and sign in again to use media.');
    if (!response.ok) {
      const page = new DOMParser().parseFromString(await response.text(), 'text/html');
      throw new Error(page.querySelector('[role="alert"]')?.textContent.trim()
        || (response.status === 413 ? 'Each file must be 10 MB or smaller.' : 'Could not load or upload media. Please try again.'));
    }
    if (!response.headers.get('content-type')?.includes('application/json')) {
      throw new Error('Could not confirm the media response. Refresh the page before trying again.');
    }
    return response.json();
  }

  function createLibraryPicker(dialog) {
    const search = dialog.querySelector('[data-content-picker-search]');
    const grid = dialog.querySelector('[data-content-picker-grid]');
    const status = dialog.querySelector('[data-content-picker-status]');
    const previous = dialog.querySelector('[data-content-picker-previous]');
    const next = dialog.querySelector('[data-content-picker-next]');
    const pageLabel = dialog.querySelector('[data-content-picker-page]');
    let active = null;
    let page = 1;
    let requestId = 0;
    let controller;
    let timer;

    async function load(current = 1) {
      if (!active) return;
      controller?.abort();
      controller = new AbortController();
      const request = ++requestId;
      page = current;
      previous.disabled = true;
      next.disabled = true;
      pageLabel.textContent = `Page ${page}`;
      grid.replaceChildren();
      grid.setAttribute('aria-busy', 'true');
      status.textContent = 'Loading media...';
      status.dataset.state = 'loading';
      const url = new URL('/ord-manage/media/picker', window.location.origin);
      url.searchParams.set('workspace_id', active.workspace);
      url.searchParams.set('q', search.value.trim());
      url.searchParams.set('page', String(page));
      try {
        const data = await mediaResponse(await fetch(url, {
          headers: { Accept: 'application/json' },
          credentials: 'same-origin',
          signal: controller.signal,
        }));
        if (request !== requestId || !dialog.open) return;
        if (!Array.isArray(data.assets)) throw new Error('Could not load the media library.');
        data.assets.forEach((asset) => {
          if (!validMediaUrl(asset.url) || typeof asset.name !== 'string') return;
          const button = document.createElement('button');
          button.type = 'button';
          button.className = 'content-picker-item';
          button.setAttribute('aria-label', `Choose ${asset.name}`);
          button.setAttribute('aria-pressed', String(asset.url === active.selected));
          const thumbnail = document.createElement('span');
          thumbnail.className = 'content-picker-thumbnail';
          const imageUrl = thumbnailUrl(asset.url);
          if (imageUrl) {
            const image = document.createElement('img');
            image.src = imageUrl;
            image.alt = '';
            image.loading = 'lazy';
            image.addEventListener('error', () => { thumbnail.textContent = 'Image'; });
            thumbnail.append(image);
          } else {
            thumbnail.textContent = asset.url.split('.').pop().toUpperCase();
          }
          const name = document.createElement('strong');
          name.textContent = asset.name;
          name.title = asset.name;
          const size = document.createElement('small');
          size.textContent = asset.size || '';
          button.append(thumbnail, name, size);
          button.addEventListener('click', () => {
            active.choose(asset);
            dialog.close();
          });
          grid.append(button);
        });
        status.textContent = data.assets.length ? 'Choose a file below.'
          : search.value.trim() ? 'No files match your search.' : 'Your library is empty. Close this window and drop a file into the field to upload it.';
        status.dataset.state = 'ready';
        previous.disabled = page <= 1;
        next.disabled = data.has_more !== true;
      } catch (error) {
        if (request !== requestId || error.name === 'AbortError' || !dialog.open) return;
        status.textContent = error.message || 'Could not load media. Please try again.';
        status.dataset.state = 'error';
        previous.disabled = page <= 1;
      } finally {
        if (request === requestId) grid.setAttribute('aria-busy', 'false');
      }
    }

    search.addEventListener('input', () => {
      clearTimeout(timer);
      controller?.abort();
      requestId += 1;
      grid.replaceChildren();
      previous.disabled = true;
      next.disabled = true;
      status.textContent = 'Searching media...';
      timer = setTimeout(() => load(1), 250);
    });
    previous.addEventListener('click', () => load(Math.max(1, page - 1)));
    next.addEventListener('click', () => load(page + 1));
    dialog.querySelector('[data-content-picker-close]').addEventListener('click', () => dialog.close());
    dialog.addEventListener('click', (event) => {
      if (event.target !== dialog) return;
      const bounds = dialog.getBoundingClientRect();
      if (event.clientX < bounds.left || event.clientX > bounds.right || event.clientY < bounds.top || event.clientY > bounds.bottom) dialog.close();
    });
    dialog.addEventListener('close', () => {
      controller?.abort();
      clearTimeout(timer);
      requestId += 1;
      active = null;
    });
    return (config) => {
      active = config;
      search.value = '';
      dialog.showModal();
      search.focus();
      load(1);
    };
  }

  function fieldKey(label) {
    let key = label.replace(/[A-Z]/g, (c) => c.toLowerCase())
      .replace(/[^a-z0-9]+/g, '_').replace(/^_+|_+$/g, '');
    if (!key) return label.trim() ? 'field' : '';
    if (/^[0-9]/.test(key)) key = `field_${key}`;
    return key.slice(0, 64).replace(/_+$/g, '');
  }

  function collectionSlug(name) {
    let slug = name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');
    if (!slug) return name.trim() ? 'collection' : '';
    if (/^[0-9]/.test(slug)) slug = `collection-${slug}`;
    return slug.slice(0, 64).replace(/-+$/g, '');
  }

  function updateSaveButtons(form) {
    const busy = !!form.querySelector('[data-content-media][aria-busy="true"]');
    uploadForms.get(form).forEach((disabled, button) => {
      button.disabled = disabled || busy;
    });
  }

  function enableContentControls() {
    document.querySelectorAll('[data-field-builder]').forEach((form) => {
      if (form.dataset.contentBound) return;
      form.dataset.contentBound = 'true';
      const label = form.querySelector('[name="label"]');
      const key = form.querySelector('[name="key"]');
      let automatic = !key.value || key.value === fieldKey(label.value);
      const updateKey = () => { if (automatic) key.value = fieldKey(label.value); };
      label.addEventListener('input', updateKey);
      key.addEventListener('input', () => {
        automatic = !key.value || key.value === fieldKey(label.value);
      });
      updateKey();
    });

    document.querySelectorAll('[data-collection-form]').forEach((form) => {
      if (form.dataset.contentBound) return;
      form.dataset.contentBound = 'true';
      const name = form.querySelector('[name="name"]');
      const slug = form.querySelector('[name="slug"]');
      let automatic = !slug.value || slug.value === collectionSlug(name.value);
      const updateSlug = () => { if (automatic) slug.value = collectionSlug(name.value); };
      name.addEventListener('input', updateSlug);
      slug.addEventListener('input', () => {
        automatic = !slug.value || slug.value === collectionSlug(name.value);
      });
      updateSlug();
    });

    document.querySelectorAll('[data-serp-preview]').forEach((preview) => {
      if (preview.dataset.contentBound) return;
      preview.dataset.contentBound = 'true';
      const metaTitle = document.getElementById(preview.dataset.titleInput);
      const metaDesc = document.getElementById(preview.dataset.descInput);
      const entryTitle = document.getElementById('entry-title');
      const entrySlug = document.getElementById('entry-slug');
      const outTitle = preview.querySelector('[data-serp-title]');
      const outDesc = preview.querySelector('[data-serp-desc]');
      const outDomain = preview.querySelector('[data-serp-domain]');
      const outPath = preview.querySelector('[data-serp-path]');
      const clip = (text, max) =>
        text.length > max ? `${text.slice(0, max - 1).trimEnd()}…` : text;
      const update = () => {
        const title = metaTitle?.value.trim() || entryTitle?.value.trim() || 'Page title';
        outTitle.textContent = clip(title, 60);
        const desc = metaDesc?.value.trim() || '';
        outDesc.textContent = desc
          ? clip(desc, 160)
          : 'Add a meta description to control how this page appears in search results.';
        outDesc.classList.toggle('serp-empty', !desc);
        outDomain.textContent = `https://${preview.dataset.domain || window.location.host}`;
        const path = (preview.dataset.urlPattern || '/')
          .replace('{slug}', entrySlug?.value.trim() || 'slug');
        outPath.textContent = path.split('/').filter(Boolean)
          .map((part) => ` › ${part}`).join('');
      };
      [metaTitle, metaDesc, entryTitle, entrySlug].forEach((input) => {
        input?.addEventListener('input', update);
      });
      update();
    });

    document.querySelectorAll('[data-social-preview]').forEach((preview) => {
      if (preview.dataset.contentBound) return;
      preview.dataset.contentBound = 'true';
      const byId = (id) => (id ? document.getElementById(id) : null);
      const inputs = [
        'titleInput', 'titleFallback', 'descInput', 'descFallback',
        'imageInput', 'imageFallback',
      ].map((name) => byId(preview.dataset[name]));
      inputs.push(document.getElementById('entry-title'));
      const firstValue = (...els) => {
        for (const el of els) {
          const text = el?.value.trim();
          if (text) return text;
        }
        return '';
      };
      const clip = (text, max) =>
        text.length > max ? `${text.slice(0, max - 1).trimEnd()}…` : text;
      const update = () => {
        const title = firstValue(inputs[0], inputs[1], inputs[6]) || 'Page title';
        const desc = firstValue(inputs[2], inputs[3]);
        const image = firstValue(inputs[4], inputs[5]);
        const domain = (preview.dataset.domain || window.location.host)
          .replace(/^https?:\/\//, '').replace(/\/+$/, '');
        preview.querySelectorAll('[data-social-title]')
          .forEach((el) => { el.textContent = clip(title, 88); });
        preview.querySelectorAll('[data-social-desc]').forEach((el) => {
          el.textContent = desc ? clip(desc, 120) : 'Add a social or meta description.';
          el.classList.toggle('serp-empty', !desc);
        });
        preview.querySelectorAll('[data-social-domain]')
          .forEach((el) => { el.textContent = domain; });
        preview.querySelectorAll('[data-social-img]').forEach((el) => {
          const src = image ? (thumbnailUrl(image) || image) : '';
          el.innerHTML = src ? `<img src="${src}" alt="">` : '';
          el.classList.toggle('social-img-empty', !src);
        });
      };
      inputs.forEach((el) => {
        el?.addEventListener('input', update);
        el?.addEventListener('change', update);
      });
      update();
    });

    document.querySelectorAll('[data-content-rich]').forEach((group) => {
      if (group.dataset.contentBound) return;
      group.dataset.contentBound = 'true';
      const input = group.querySelector('input[type="hidden"]');
      const editor = group.querySelector('[data-content-rich-editor]');
      const source = group.querySelector('[data-content-rich-source]');
      const codeToggle = group.querySelector('[data-rich-code]');
      const codeTags = {
        bold: ['<strong>', '</strong>'],
        italic: ['<em>', '</em>'],
        underline: ['<u>', '</u>'],
        strikeThrough: ['<s>', '</s>'],
        h1: ['<h1>', '</h1>'],
        h2: ['<h2>', '</h2>'],
        h3: ['<h3>', '</h3>'],
        h4: ['<h4>', '</h4>'],
        h5: ['<h5>', '</h5>'],
      };
      const codeEdit = (cmd) => {
        const start = source.selectionStart;
        const end = source.selectionEnd;
        const selected = source.value.slice(start, end);
        if (cmd === 'removeFormat') {
          source.setRangeText(selected.replace(/<[^>]+>/g, ''), start, end, 'select');
        } else if (cmd === 'insertUnorderedList' || cmd === 'insertOrderedList') {
          const tag = cmd === 'insertOrderedList' ? 'ol' : 'ul';
          const items = (selected || 'List item')
            .split('\n')
            .map((line) => `  <li>${line.replace(/<\/?(li|ul|ol)>/g, '').trim() || 'List item'}</li>`)
            .join('\n');
          source.setRangeText(`<${tag}>\n${items}\n</${tag}>`, start, end, 'select');
        } else if (cmd === 'createLink') {
          const url = window.prompt('Link URL (https://...)', 'https://');
          if (!url || url === 'https://') return;
          source.setRangeText(`<a href="${url}">${selected || url}</a>`, start, end, 'select');
        } else {
          const [open, close] = codeTags[cmd] || [];
          if (!open) return;
          source.setRangeText(open + selected + close, start, end, 'select');
        }
        source.focus();
        sync();
      };
      const toParagraphs = (html) => {
        const template = document.createElement('template');
        template.innerHTML = html;
        template.content.querySelectorAll('div').forEach((div) => {
          const paragraph = document.createElement('p');
          paragraph.innerHTML = div.innerHTML;
          div.replaceWith(paragraph);
        });
        return template.innerHTML;
      };
      editor.innerHTML = input.value;
      try {
        document.execCommand('defaultParagraphSeparator', false, 'p');
      } catch {}
      const sync = () => {
        input.value = editor.hidden ? source.value : toParagraphs(editor.innerHTML);
      };
      editor.addEventListener('input', sync);
      editor.addEventListener('blur', sync);
      source.addEventListener('input', sync);
      codeToggle.addEventListener('click', () => {
        const showCode = editor.hidden !== true;
        if (showCode) {
          source.value = toParagraphs(editor.innerHTML);
          editor.hidden = true;
          source.hidden = false;
          codeToggle.setAttribute('aria-pressed', 'true');
          codeToggle.title = 'Back to editor';
        } else {
          editor.innerHTML = source.value;
          source.hidden = true;
          editor.hidden = false;
          codeToggle.setAttribute('aria-pressed', 'false');
          codeToggle.title = 'View HTML source';
        }
        sync();
      });
      group.querySelectorAll('[data-rich-cmd]').forEach((button) => {
        button.addEventListener('click', () => {
          const cmd = button.dataset.richCmd;
          if (editor.hidden) {
            codeEdit(cmd);
            return;
          }
          editor.focus();
          if (cmd === 'createLink') {
            const url = window.prompt('Link URL (https://...)', 'https://');
            if (url && url !== 'https://') {
              document.execCommand('createLink', false, url);
            }
          } else if (/^h[1-5]$/.test(cmd)) {
            document.execCommand('formatBlock', false, cmd);
          } else {
            document.execCommand(cmd, false, null);
          }
          sync();
        });
      });
    });

    document.querySelectorAll('[data-content-media]').forEach((group) => {
      if (group.dataset.contentBound) return;
      const form = group.closest('form');
      if (!form) return;
      group.dataset.contentBound = 'true';
      const value = group.querySelector('[data-content-media-value]');
      const selection = group.querySelector('[data-content-media-selection]');
      const name = group.querySelector('[data-content-media-name]');
      const preview = group.querySelector('[data-content-media-preview]');
      const icon = group.querySelector('[data-content-media-icon]');
      const input = group.querySelector('[data-content-media-file]');
      const upload = group.querySelector('[data-content-media-submit]');
      const zone = group.querySelector('[data-content-media-dropzone]');
      const library = group.querySelector('[data-content-media-library]');
      const remove = group.querySelector('[data-content-media-remove]');
      const clear = group.querySelector('[data-content-media-clear]');
      const status = group.querySelector('[data-content-media-status]');
      const pendingMessage = 'Upload the selected file before saving this form, or cancel the file selection.';
      let busy = false;

      if (!uploadForms.has(form)) {
        uploadForms.set(form, new Map(
          [...form.querySelectorAll('button[type="submit"], input[type="submit"]')]
            .map((button) => [button, button.disabled])
        ));
        form.addEventListener('submit', (event) => {
          const pending = [...form.querySelectorAll('[data-content-media-file]')]
            .find((file) => file.files.length);
          if (pending) {
            event.preventDefault();
            if (!pending.disabled) pending.reportValidity();
          }
          if (form.querySelector('[data-content-media][aria-busy="true"]')) event.preventDefault();
          const missing = [...form.querySelectorAll('[data-content-media][data-required="true"]')]
            .find((field) => !field.querySelector('[data-content-media-value]').value);
          if (missing) {
            event.preventDefault();
            missing.querySelector('[data-content-media-status]').textContent = 'Choose or upload a file for this required field.';
            missing.querySelector('[data-content-media-status]').dataset.state = 'error';
            missing.querySelector('[data-content-media-library]').focus();
          }
        });
      }

      const message = (text, error = false) => {
        status.textContent = text;
        status.dataset.state = error ? 'error' : 'ready';
      };
      const updatePreview = () => {
        const image = thumbnailUrl(value.value);
        selection.hidden = !value.value;
        preview.hidden = !image;
        icon.hidden = !!image;
        if (image) preview.src = image;
        else preview.removeAttribute('src');
      };
      preview.addEventListener('error', () => { preview.hidden = true; icon.hidden = false; });
      updatePreview();

      const clearFile = () => {
        input.value = '';
        input.setCustomValidity('');
        upload.hidden = true;
        clear.hidden = true;
        message('');
      };
      const chooseAsset = (asset) => {
        clearFile();
        value.value = asset.url;
        name.textContent = asset.name;
        value.dispatchEvent(new Event('change', { bubbles: true }));
        updatePreview();
      };
      clear.addEventListener('click', clearFile);
      remove.hidden = false;
      remove.addEventListener('click', () => {
        value.value = '';
        value.dispatchEvent(new Event('change', { bubbles: true }));
        updatePreview();
        message('Selection removed. The file is still in your media library.');
      });
      library.addEventListener('click', () => {
        const dialog = document.getElementById('content-media-picker');
        if (!dialog || busy) return;
        if (!libraryPickers.has(dialog)) libraryPickers.set(dialog, createLibraryPicker(dialog));
        libraryPickers.get(dialog)({
          workspace: form.querySelector('[name="workspace_id"]').value,
          selected: value.value,
          choose: (asset) => {
            chooseAsset(asset);
            message(`${asset.name} selected. Save the form to keep this selection.`);
          },
        });
      });

      async function uploadFile() {
        const file = input.files[0];
        if (busy || !file || file.size > Number(group.dataset.maxBytes)) return;
        busy = true;
        group.setAttribute('aria-busy', 'true');
        input.disabled = true;
        upload.disabled = true;
        clear.disabled = true;
        library.disabled = true;
        remove.disabled = true;
        upload.hidden = true;
        clear.hidden = true;
        updateSaveButtons(form);
        message(`Uploading ${file.name}...`);
        try {
          const body = new FormData();
          body.append('csrf', form.querySelector('[name="csrf"]').value);
          body.append('workspace_id', form.querySelector('[name="workspace_id"]').value);
          body.append('file', file);
          const result = await mediaResponse(await fetch('/ord-manage/media/upload', {
            method: 'POST',
            headers: { Accept: 'application/json' },
            credentials: 'same-origin',
            body,
          }));
          const asset = result.assets?.[0];
          if (!asset || typeof asset.name !== 'string'
            || !validMediaUrl(asset.url)) {
            throw new Error('Could not confirm the uploaded file.');
          }
          chooseAsset(asset);
          message(`${asset.name} uploaded and selected. Save the form to keep this selection.`);
        } catch (error) {
          upload.hidden = false;
          clear.hidden = false;
          message(error instanceof TypeError
            ? 'The upload could not be confirmed. Check the media library before retrying.'
            : error.message || 'Could not upload the file. Please try again.', true);
        } finally {
          busy = false;
          group.setAttribute('aria-busy', 'false');
          input.disabled = false;
          upload.disabled = !input.files.length;
          clear.disabled = false;
          library.disabled = false;
          remove.disabled = false;
          updateSaveButtons(form);
        }
      }
      upload.addEventListener('click', uploadFile);
      const fileChanged = () => {
        const file = input.files[0];
        if (!file) {
          clearFile();
          return;
        }
        const error = input.files.length !== 1 ? 'Choose one file for each media field.'
          : file.size > Number(group.dataset.maxBytes) ? 'Each file must be 10 MB or smaller.' : '';
        input.setCustomValidity(error || pendingMessage);
        if (error) {
          upload.hidden = true;
          clear.hidden = false;
          message(error, true);
          return;
        }
        uploadFile();
      };
      input.addEventListener('change', fileChanged);
      let dragDepth = 0;
      zone.addEventListener('dragenter', (event) => {
        event.preventDefault();
        if (busy) return;
        dragDepth += 1;
        zone.dataset.dragging = 'true';
      });
      zone.addEventListener('dragover', (event) => {
        event.preventDefault();
        if (event.dataTransfer) event.dataTransfer.dropEffect = busy ? 'none' : 'copy';
      });
      zone.addEventListener('dragleave', (event) => {
        event.preventDefault();
        dragDepth = Math.max(0, dragDepth - 1);
        if (!dragDepth) zone.dataset.dragging = 'false';
      });
      zone.addEventListener('drop', (event) => {
        event.preventDefault();
        dragDepth = 0;
        zone.dataset.dragging = 'false';
        if (busy || !event.dataTransfer?.files.length) return;
        if (event.dataTransfer.files.length !== 1) {
          message('Choose one file for each media field.', true);
          return;
        }
        try {
          const files = new DataTransfer();
          files.items.add(event.dataTransfer.files[0]);
          input.files = files.files;
          fileChanged();
        } catch {
          message('Use browse files to upload in this browser.', true);
        }
      });
      group.querySelector('[data-content-media-upload]').hidden = false;
    });
  }

  enableContentControls();
  document.addEventListener('htmx:afterSwap', enableContentControls);
})();
