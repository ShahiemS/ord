(() => {
  const uploadForms = new WeakMap();
  const libraryPickers = new WeakMap();

  function validMediaUrl(url) {
    return typeof url === 'string' && /^\/uploads\/[a-f0-9]{64}\/[a-z0-9_.-]+$/i.test(url);
  }

  function thumbnailUrl(url) {
    return validMediaUrl(url) && /\.(png|jpe?g|webp|gif|avif)$/i.test(url)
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
    const fileInput = dialog.querySelector('[data-content-picker-file]');
    const uploadButton = dialog.querySelector('[data-content-picker-upload]');
    let active = null;
    let replacing = null;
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
          const item = document.createElement('article');
          item.className = 'content-picker-item';
          item.dataset.selected = String(asset.url === active.selected);
          const choose = document.createElement('button');
          choose.type = 'button';
          choose.className = 'content-picker-select';
          choose.setAttribute('aria-label', `Choose ${asset.name}`);
          choose.setAttribute('aria-pressed', String(asset.url === active.selected));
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
          choose.append(thumbnail, name, size);
          choose.addEventListener('click', () => {
            active.choose(asset);
            dialog.close();
          });
          item.append(choose);
          if (Number.isFinite(asset.id) && asset.mime_type?.startsWith('image/')) {
            const replace = document.createElement('button');
            replace.type = 'button';
            replace.className = 'content-picker-replace';
            replace.textContent = 'Replace';
            replace.title = `Replace ${asset.name}`;
            replace.addEventListener('click', () => {
              replacing = asset;
              fileInput.accept = '.png,.jpg,.jpeg,.webp,.gif';
              fileInput.value = '';
              fileInput.click();
            });
            item.append(replace);
          }
          grid.append(item);
        });
        status.textContent = data.assets.length ? 'Choose a file below.'
          : search.value.trim() ? 'No files match your search.' : 'Your library is empty. Upload a new file to get started.';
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

    fileInput.addEventListener('change', async () => {
      const file = fileInput.files[0];
      const asset = replacing;
      replacing = null;
      fileInput.value = '';
      if (!file || !active) return;
      if (file.size > 10 * 1024 * 1024) {
        status.textContent = 'Each file must be 10 MB or smaller.';
        status.dataset.state = 'error';
        return;
      }
      grid.setAttribute('aria-busy', 'true');
      try {
        const body = new FormData();
        body.append('csrf', active.csrf);
        body.append('workspace_id', active.workspace);
        body.append('file', file);
        if (asset) {
          status.textContent = `Replacing ${asset.name}...`;
          status.dataset.state = 'loading';
          const data = await mediaResponse(await fetch(`/ord-manage/media/${asset.id}/replace`, {
            method: 'POST',
            headers: { Accept: 'application/json' },
            credentials: 'same-origin',
            body,
          }));
          const updated = data.asset;
          if (!updated || !validMediaUrl(updated.url) || typeof updated.name !== 'string') {
            throw new Error('Could not confirm the replacement.');
          }
          if (!dialog.open || !active) return;
          if (active.selected === asset.url) {
            active.selected = updated.url;
            active.choose(updated);
          }
          await load(page);
          if (dialog.open) {
            status.textContent = `${updated.name} replaced.`;
            status.dataset.state = 'ready';
          }
        } else {
          status.textContent = `Uploading ${file.name}...`;
          status.dataset.state = 'loading';
          const data = await mediaResponse(await fetch('/ord-manage/media/upload', {
            method: 'POST',
            headers: { Accept: 'application/json' },
            credentials: 'same-origin',
            body,
          }));
          const uploaded = data.assets?.[0];
          if (!uploaded || !validMediaUrl(uploaded.url) || typeof uploaded.name !== 'string') {
            throw new Error('Could not confirm the uploaded file.');
          }
          if (!dialog.open || !active) return;
          active.choose(uploaded);
          dialog.close();
        }
      } catch (error) {
        if (dialog.open) {
          status.textContent = error.message || (asset ? 'Could not replace the image. Please try again.' : 'Could not upload the file. Please try again.');
          status.dataset.state = 'error';
        }
      } finally {
        if (dialog.open) grid.setAttribute('aria-busy', 'false');
      }
    });

    uploadButton.addEventListener('click', () => {
      replacing = null;
      fileInput.accept = '.png,.jpg,.jpeg,.webp,.gif,.pdf,.txt,.csv,.zip,.docx,.xlsx,.pptx';
      fileInput.value = '';
      fileInput.click();
    });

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

  function bindRichEditor(group) {
    const input = group.querySelector('input[type="hidden"]');
    const editor = group.querySelector('[data-content-rich-editor]');
    const source = group.querySelector('[data-content-rich-source]');
    const codeToggle = group.querySelector('[data-rich-code]');
    const expandToggle = group.querySelector('[data-rich-expand]');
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
      input.dispatchEvent(new Event('input', { bubbles: true }));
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
    expandToggle.addEventListener('click', () => {
      const expanded = group.classList.toggle('content-rich-expanded');
      expandToggle.setAttribute('aria-pressed', expanded ? 'true' : 'false');
      expandToggle.title = expanded ? 'Collapse editor' : 'Expand editor';
      expandToggle.setAttribute('aria-label', expandToggle.title);
    });
    const editLink = () => {
      const code = editor.hidden;
      const start = source.selectionStart;
      const end = source.selectionEnd;
      const selection = window.getSelection();
      let range;
      let current;
      if (!code) {
        editor.focus();
        if (!selection.rangeCount || !editor.contains(selection.anchorNode)
            || !editor.contains(selection.focusNode)) return;
        range = selection.getRangeAt(0).cloneRange();
        const node = range.commonAncestorContainer;
        current = (node.nodeType === Node.ELEMENT_NODE ? node : node.parentElement).closest('a[href]');
        // Selecting a whole link can put the range endpoints in its parent.
        if (!current && !range.collapsed) {
          const links = [...editor.querySelectorAll('a[href]')].filter(a => range.intersectsNode(a));
          if (links.length === 1 && range.toString().trim() === links[0].textContent.trim()) {
            current = links[0];
          }
        }
      }
      const needsLabel = code ? start === end : range.collapsed && !current;
      const dialog = document.createElement('dialog');
      dialog.className = 'content-link-dialog';
      const title = current ? 'Edit link' : 'Insert link';
      dialog.setAttribute('aria-label', title);
      dialog.innerHTML = `
        <form method="dialog">
          <p class="content-link-dialog-title">${title}</p>
          <label class="content-link-dialog-field"><span>URL</span>
            <input name="url" type="text" inputmode="url" placeholder="https://" maxlength="2048" required autofocus>
          </label>
          ${needsLabel || current ? '<label class="content-link-dialog-field"><span>Link text (optional)</span><input name="label" type="text" placeholder="Use the URL"></label>' : ''}
          <label class="content-link-dialog-field"><span>Open link in</span>
            <select class="site-select" name="destination">
              <option value="_self">Same tab</option>
              <option value="_blank">New tab</option>
            </select>
          </label>
          <div class="content-link-dialog-actions settings-form-actions">
            <button type="button" class="secondary">Cancel</button>
            <button type="submit" class="primary" value="apply">Apply link</button>
          </div>
        </form>`;
      const form = dialog.querySelector('form');
      const { url, destination, label } = form.elements;
      if (current) {
        url.value = current.getAttribute('href') || '';
        label.value = current.textContent;
        destination.value = current.target === '_blank' ? '_blank' : '_self';
      }
      url.addEventListener('input', () => url.setCustomValidity(''));
      form.addEventListener('submit', (event) => {
        const href = url.value.trim();
        let protocol;
        try { protocol = new URL(href, document.baseURI).protocol; } catch {}
        if (!href || !['http:', 'https:', 'mailto:', 'tel:'].includes(protocol)) {
          event.preventDefault();
          url.setCustomValidity('Enter a web address, relative path, email link or phone link.');
          url.reportValidity();
        }
      });
      form.querySelector('button[type="button"]').addEventListener('click', () => dialog.close());
      dialog.addEventListener('close', () => {
        dialog.remove();
        if (!group.isConnected) return;
        if (code) {
          source.focus();
          source.setSelectionRange(start, end);
        } else {
          editor.focus();
          selection.removeAllRanges();
          selection.addRange(range);
        }
        if (dialog.returnValue !== 'apply') return;
        const href = url.value.trim();
        const apply = (link) => {
          link.setAttribute('href', href);
          if (destination.value === '_blank') {
            link.target = '_blank';
            link.relList.add('noopener', 'noreferrer');
          } else {
            link.removeAttribute('target');
          }
        };
        if (current) {
          apply(current);
          if (label.value !== current.textContent) {
            current.textContent = label.value.trim() || href;
          }
        } else if (code || needsLabel) {
          const link = document.createElement('a');
          apply(link);
          if (needsLabel) link.textContent = label.value.trim() || href;
          if (code) {
            // Escape the attributes but leave the selected source markup intact.
            const html = needsLabel ? link.outerHTML
              : link.outerHTML.replace('</a>', () => source.value.slice(start, end) + '</a>');
            source.setRangeText(html, start, end, 'select');
          } else {
            document.execCommand('insertHTML', false, link.outerHTML);
          }
        } else {
          // Native linking preserves inline formatting and selections across paragraphs.
          document.execCommand('createLink', false, href);
          editor.querySelectorAll('a').forEach((link) => {
            if (selection.containsNode(link, true) && link.getAttribute('href') === href) apply(link);
          });
        }
        sync();
      }, { once: true });
      document.body.append(dialog);
      dialog.showModal();
    };
    editor.addEventListener('contextmenu', (event) => {
      const link = event.target.closest('a[href]');
      if (!link || !editor.contains(link)) return;
      event.preventDefault();
      editor.focus();
      const range = document.createRange();
      range.selectNodeContents(link);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      editLink();
    });
    group.querySelectorAll('[data-rich-cmd]').forEach((button) => {
      const cmd = button.dataset.richCmd;
      if (cmd === 'createLink') {
        button.addEventListener('mousedown', (event) => event.preventDefault());
        button.addEventListener('click', editLink);
        return;
      }
      button.addEventListener('click', () => {
        if (editor.hidden) {
          codeEdit(cmd);
          return;
        }
        editor.focus();
        if (/^h[1-5]$/.test(cmd)) {
          document.execCommand('formatBlock', false, cmd);
        } else {
          document.execCommand(cmd, false, null);
        }
        sync();
      });
    });
  }

  function bindBlocks(root) {
    const form = root.closest('form');
    const input = root.querySelector('[data-content-blocks-value]');
    const list = root.querySelector('[data-content-blocks-list]');
    const templates = {};
    root.querySelectorAll('template[data-block-template]').forEach((template) => {
      templates[template.dataset.blockTemplate] = template;
    });
    const formOptions = document.querySelector('template[data-ord-form-options]');
    if (formOptions && templates.form) {
      templates.form.content.querySelector('[data-block-field="form_id"]')
        .replaceChildren(formOptions.content.cloneNode(true));
      root.querySelector('[data-blocks-add="form"]').hidden = false;
    }

    const readFields = (scope, attr) => {
      const data = {};
      scope.querySelectorAll(`[${attr}]`).forEach((field) => {
        const name = field.dataset[attr === 'data-block-field' ? 'blockField' : 'repeaterField'];
        if (field.type === 'checkbox') {
          if (field.checked) data[name] = 'true';
        } else if (field.value) {
          data[name] = field.value;
        }
      });
      return data;
    };

    const serialize = () => {
      input.value = JSON.stringify(
        [...list.querySelectorAll('[data-content-block]')].map((block) => {
          const data = { type: block.dataset.blockType, ...readFields(block, 'data-block-field') };
          block.querySelectorAll('[data-block-repeater]').forEach((repeater) => {
            data[repeater.dataset.blockRepeater] = [
              ...repeater.querySelectorAll('[data-repeater-item]'),
            ].map((item) => readFields(item, 'data-repeater-field'));
          });
          return data;
        })
      );
    };

    const updateImage = (block) => {
      const url = block.querySelector('[data-block-field="url"]').value;
      const preview = block.querySelector('[data-block-image]');
      const image = preview.querySelector('img');
      const clear = block.querySelector('[data-block-image-clear]');
      preview.hidden = !url;
      clear.hidden = !url;
      const thumbnail = thumbnailUrl(url);
      if (thumbnail) {
        image.src = thumbnail;
        image.hidden = false;
      } else {
        image.removeAttribute('src');
      }
    };

    const updateSubImage = (hidden, container) => {
      const preview = container.querySelector('[data-sub-image]');
      const image = preview.querySelector('[data-sub-thumb]');
      const icon = preview.querySelector('[data-sub-icon]');
      const name = preview.querySelector('[data-sub-name]');
      const clear = container.querySelector('[data-sub-clear]');
      preview.hidden = !hidden.value;
      clear.hidden = !hidden.value;
      const thumbnail = thumbnailUrl(hidden.value);
      if (thumbnail) {
        image.src = thumbnail;
        image.hidden = false;
        icon.hidden = true;
      } else {
        image.removeAttribute('src');
        image.hidden = true;
        icon.hidden = !hidden.value;
      }
      name.textContent = hidden.value ? hidden.value.split('/').pop() : '';
    };

    const pickMedia = (selected, choose) => {
      const dialog = document.getElementById('content-media-picker');
      if (!dialog || !form) return;
      if (!libraryPickers.has(dialog)) {
        libraryPickers.set(dialog, createLibraryPicker(dialog));
      }
      libraryPickers.get(dialog)({
        workspace: form.querySelector('[name="workspace_id"]').value,
        csrf: form.querySelector('[name="csrf"]').value,
        selected,
        choose,
      });
    };

    const syncLibraryAlt = (field, asset) => {
      const scope = field.closest('[data-repeater-item]')
        || field.closest('[data-content-block]');
      if (!scope) return;
      const key = field.dataset.blockField || field.dataset.repeaterField || '';
      const keys = [`${key}_alt`, `${key}_alt_text`, 'alt', 'alt_text'];
      const alt = keys.map((name) => scope.querySelector(
        `[data-block-field="${name}"], [data-repeater-field="${name}"]`
      )).find((candidate) => candidate && candidate !== field);
      if (alt) alt.value = typeof asset.alt_text === 'string' ? asset.alt_text : '';
    };

    const bindScope = (scope) => {
      scope.querySelectorAll('[data-content-rich]').forEach((rich) => {
        if (rich.dataset.contentBound) return;
        rich.dataset.contentBound = 'true';
        bindRichEditor(rich);
      });
      scope.querySelectorAll('[data-sub-media]').forEach((button) => {
        const container = button.closest('.content-sub-media');
        const hidden = container.querySelector('input[type="hidden"]');
        updateSubImage(hidden, container);
        button.addEventListener('click', () => {
          pickMedia(hidden.value, (asset) => {
            hidden.value = asset.url;
            updateSubImage(hidden, container);
            syncLibraryAlt(hidden, asset);
            serialize();
          });
        });
        container.querySelector('[data-sub-clear]').addEventListener('click', () => {
          hidden.value = '';
          updateSubImage(hidden, container);
          syncLibraryAlt(hidden, { alt_text: '' });
          serialize();
        });
      });
      scope.querySelectorAll('[data-sub-link]').forEach((wrap) => {
        if (wrap.dataset.linkBound) return;
        wrap.dataset.linkBound = 'true';
        const key = wrap.dataset.subLink;
        const input = (part) =>
          wrap.querySelector(`[data-block-field="${key}_${part}"], [data-repeater-field="${key}_${part}"]`);
        const summary = wrap.querySelector('[data-link-summary]');
        const summaryText = wrap.querySelector('[data-link-text]');
        const targetText = wrap.querySelector('[data-link-target-text]');
        const clear = wrap.querySelector('[data-link-clear]');
        const dialog = wrap.querySelector('dialog');
        const sync = () => {
          const url = input('url').value;
          const label = input('label').value;
          const linked = Boolean(url || label);
          summary.hidden = !linked;
          clear.hidden = !linked;
          summaryText.textContent = label || url;
          targetText.textContent =
            input('target').value === '_blank' ? `${url} · opens in a new tab` : url;
        };
        wrap.querySelector('[data-link-set]').addEventListener('click', () => {
          dialog.querySelector('[data-link-label]').value = input('label').value;
          dialog.querySelector('[data-link-url]').value = input('url').value;
          dialog.querySelector('[data-link-target]').value = input('target').value || '_self';
          dialog.showModal();
        });
        dialog.addEventListener('click', (event) => {
          if (event.target === dialog) dialog.close();
        });
        dialog.querySelector('[data-link-apply]').addEventListener('click', () => {
          input('label').value = dialog.querySelector('[data-link-label]').value.trim();
          input('url').value = dialog.querySelector('[data-link-url]').value.trim();
          input('target').value = dialog.querySelector('[data-link-target]').value;
          dialog.close();
          sync();
          serialize();
        });
        dialog.querySelector('[data-link-cancel]').addEventListener('click', () => dialog.close());
        clear.addEventListener('click', () => {
          input('label').value = '';
          input('url').value = '';
          input('target').value = '';
          dialog.close();
          sync();
          serialize();
        });
        sync();
      });
    };

    const bindRepeater = (repeater) => {
      const rows = repeater.querySelector('[data-repeater-list]');
      const template = repeater.querySelector('template[data-repeater-template]');
      const addItem = (values = {}) => {
        const item = template.content.firstElementChild.cloneNode(true);
        Object.entries(values).forEach(([key, value]) => {
          const field = item.querySelector(`[data-repeater-field="${key}"]`);
          if (!field || typeof value !== 'string') return;
          if (field.type === 'checkbox') field.checked = value === 'true';
          else field.value = value;
        });
        item.querySelector('[data-repeater-remove]').addEventListener('click', () => {
          item.remove();
          serialize();
        });
        rows.append(item);
        bindScope(item);
      };
      repeater.querySelector('[data-repeater-add]').addEventListener('click', () => {
        addItem();
        serialize();
      });
      return addItem;
    };

    const addBlock = (type, values = {}) => {
      const template = templates[type];
      if (!template) return;
      const block = template.content.firstElementChild.cloneNode(true);
      if (type === 'form' && values.form_id) {
        const select = block.querySelector('[data-block-field="form_id"]');
        if (![...select.options].some(option => option.value === values.form_id)) {
          select.add(new Option(`Unavailable form #${values.form_id}`, values.form_id));
        }
      }
      const repeaters = {};
      block.querySelectorAll('[data-block-repeater]').forEach((repeater) => {
        repeaters[repeater.dataset.blockRepeater] = bindRepeater(repeater);
      });
      Object.entries(values).forEach(([key, value]) => {
        if (Array.isArray(value)) {
          if (repeaters[key]) value.forEach((item) => repeaters[key](item));
          return;
        }
        const field = block.querySelector(`[data-block-field="${key}"]`);
        if (!field || typeof value !== 'string') return;
        if (field.type === 'checkbox') field.checked = value === 'true';
        else field.value = value;
      });
      block.querySelectorAll('[data-block-move]').forEach((button) => {
        button.addEventListener('click', () => {
          const down = Number(button.dataset.blockMove) > 0;
          const sibling = down ? block.nextElementSibling : block.previousElementSibling;
          if (!sibling) return;
          if (down) list.insertBefore(sibling, block);
          else list.insertBefore(block, sibling);
          serialize();
        });
      });
      block.querySelector('[data-block-remove]').addEventListener('click', () => {
        block.remove();
        serialize();
      });
      block.addEventListener('input', serialize);
      block.addEventListener('change', serialize);
      bindScope(block);
      if (type === 'image') {
        const url = block.querySelector('[data-block-field="url"]');
        updateImage(block);
        block.querySelector('[data-block-media]').addEventListener('click', () => {
          pickMedia(url.value, (asset) => {
            url.value = asset.url;
            updateImage(block);
            syncLibraryAlt(url, asset);
            serialize();
          });
        });
        block.querySelector('[data-block-image-clear]').addEventListener('click', () => {
          url.value = '';
          updateImage(block);
          syncLibraryAlt(url, { alt_text: '' });
          serialize();
        });
      }
      list.append(block);
      serialize();
    };

    let initial = [];
    try {
      initial = JSON.parse(input.value || '[]');
    } catch {
      initial = [];
    }
    if (Array.isArray(initial)) {
      initial.forEach((block) => {
        if (block && typeof block.type === 'string') addBlock(block.type, block);
      });
    }
    const toggle = root.querySelector('[data-blocks-toggle]');
    const menu = root.querySelector('.content-blocks-menu');
    const closeMenu = () => {
      if (!menu || menu.hidden) return;
      menu.hidden = true;
      toggle.setAttribute('aria-expanded', 'false');
    };
    if (toggle && menu) {
      toggle.addEventListener('click', () => {
        const open = menu.hidden;
        menu.hidden = !open;
        toggle.setAttribute('aria-expanded', String(open));
      });
      document.addEventListener('click', (event) => {
        if (!menu.contains(event.target) && event.target !== toggle && !toggle.contains(event.target)) {
          closeMenu();
        }
      });
      menu.addEventListener('keydown', (event) => {
        if (event.key === 'Escape') {
          closeMenu();
          toggle.focus();
        }
      });
    }
    root.querySelectorAll('[data-blocks-add]').forEach((button) => {
      button.addEventListener('click', () => {
        addBlock(button.dataset.blocksAdd);
        closeMenu();
      });
    });
    if (form) form.addEventListener('submit', serialize);
  }

  const SUB_KINDS = ['text', 'long_text', 'number', 'url', 'boolean', 'media', 'rich_text', 'repeater', 'link'];

  function bindDefsEditor(container) {
    const textarea = container.querySelector('textarea[name="blocks_config"]');
    if (!textarea) return;
    const hint = container.querySelector('.field-hint');
    const editor = document.createElement('div');
    editor.className = 'blocks-editor';
    container.insertBefore(editor, textarea);

    const kindSelect = (value, allowRepeater) => {
      const select = document.createElement('select');
      select.className = 'site-select';
      select.dataset.fKind = '';
      SUB_KINDS.forEach((kind) => {
        if (kind === 'repeater' && !allowRepeater) return;
        const option = document.createElement('option');
        option.value = kind;
        option.textContent = kind.replace('_', ' ');
        select.append(option);
      });
      select.value = value;
      return select;
    };

    const serialize = () => {
      const blocks = [...editor.querySelectorAll('[data-def-block]')].map((card) => {
        const fields = [...card.querySelectorAll(':scope > [data-def-fields] > [data-def-field]')].map(
          (row) => {
            const field = {
              key: row.querySelector('[data-f-key]').value.trim(),
              label: row.querySelector('[data-f-label]').value.trim(),
              kind: row.querySelector('[data-f-kind]').value,
            };
            if (field.kind === 'repeater') {
              field.fields = [
                ...row.querySelectorAll(':scope > [data-f-subs] [data-def-field]'),
              ].map((sub) => ({
                key: sub.querySelector('[data-f-key]').value.trim(),
                label: sub.querySelector('[data-f-label]').value.trim(),
                kind: sub.querySelector('[data-f-kind]').value,
              }));
            }
            return field;
          }
        );
        return {
          type: card.querySelector('[data-b-type]').value.trim(),
          label: card.querySelector('[data-b-label]').value.trim(),
          fields,
        };
      });
      textarea.value = blocks.length ? JSON.stringify({ blocks }) : '';
    };

    const part = (caption, control) => {
      const wrap = document.createElement('label');
      wrap.className = 'def-part';
      const span = document.createElement('span');
      span.textContent = caption;
      wrap.append(span, control);
      return wrap;
    };

    const autoKey = (labelInput, keyInput, generate) => {
      let automatic = !keyInput.value || keyInput.value === generate(labelInput.value);
      const update = () => {
        if (automatic) keyInput.value = generate(labelInput.value);
      };
      labelInput.addEventListener('input', update);
      keyInput.addEventListener('input', () => {
        automatic = !keyInput.value || keyInput.value === generate(labelInput.value);
      });
      update();
    };

    const fieldRow = (field, allowRepeater) => {
      const row = document.createElement('div');
      row.className = 'def-field';
      row.dataset.defField = '';
      const label = document.createElement('input');
      label.dataset.fLabel = '';
      label.maxLength = 100;
      label.placeholder = 'Field label';
      label.value = field.label || '';
      label.setAttribute('aria-label', 'Field label');
      const key = document.createElement('input');
      key.dataset.fKey = '';
      key.maxLength = 64;
      key.placeholder = 'field_key';
      key.className = 'collection-code-input';
      key.value = field.key || '';
      key.setAttribute('aria-label', 'Field key');
      const kind = kindSelect(field.kind || 'text', allowRepeater);
      const remove = document.createElement('button');
      remove.type = 'button';
      remove.className = 'def-remove';
      remove.title = 'Remove field';
      remove.textContent = '×';
      remove.addEventListener('click', () => {
        row.remove();
        serialize();
      });
      row.append(
        part('Label', label),
        part('Key', key),
        part('Kind', kind),
        remove
      );
      autoKey(label, key, fieldKey);
      if (allowRepeater) {
        const subs = document.createElement('div');
        subs.className = 'def-subs';
        subs.dataset.fSubs = '';
        subs.hidden = kind.value !== 'repeater';
        const addSub = document.createElement('button');
        addSub.type = 'button';
        addSub.className = 'secondary';
        addSub.textContent = 'Add item field';
        addSub.addEventListener('click', () => {
          subList.append(fieldRow({}, false));
          serialize();
        });
        const subList = document.createElement('div');
        subList.className = 'def-sub-list';
        subs.append(subList, addSub);
        row.append(subs);
        (field.fields || []).forEach((sub) => subList.append(fieldRow(sub, false)));
        kind.addEventListener('change', () => {
          subs.hidden = kind.value !== 'repeater';
        });
      }
      return row;
    };

    const blockCard = (def) => {
      const card = document.createElement('section');
      card.className = 'def-block';
      card.dataset.defBlock = '';
      const head = document.createElement('div');
      head.className = 'def-block-head';
      const label = document.createElement('input');
      label.dataset.bLabel = '';
      label.maxLength = 100;
      label.placeholder = 'Block label, e.g. CTA banner';
      label.value = def.label || '';
      label.setAttribute('aria-label', 'Block label');
      const type = document.createElement('input');
      type.dataset.bType = '';
      type.maxLength = 64;
      type.placeholder = 'block-slug';
      type.className = 'collection-code-input';
      type.value = def.type || '';
      type.setAttribute('aria-label', 'Block slug');
      const remove = document.createElement('button');
      remove.type = 'button';
      remove.className = 'def-remove';
      remove.title = 'Remove block';
      remove.textContent = '×';
      remove.addEventListener('click', () => {
        card.remove();
        serialize();
      });
      head.append(
        part('Block label', label),
        part('Slug — used in blocks/<slug>.html', type),
        remove
      );
      autoKey(label, type, (text) => {
        let slug = text
          .toLowerCase()
          .replace(/[^a-z0-9]+/g, '-')
          .replace(/^-+|-+$/g, '');
        if (!slug) return text.trim() ? 'block' : '';
        if (/^[0-9]/.test(slug)) slug = `block-${slug}`;
        return slug.slice(0, 64).replace(/-+$/g, '');
      });
      const fields = document.createElement('div');
      fields.className = 'def-fields';
      fields.dataset.defFields = '';
      (def.fields || []).forEach((field) => fields.append(fieldRow(field, true)));
      const add = document.createElement('button');
      add.type = 'button';
      add.className = 'secondary';
      add.textContent = 'Add field';
      add.addEventListener('click', () => {
        fields.append(fieldRow({}, true));
        serialize();
      });
      card.append(head, fields, add);
      return card;
    };

    const render = (defs) => {
      editor.textContent = '';
      const list = document.createElement('div');
      list.className = 'def-list';
      defs.forEach((def) => list.append(blockCard(def)));
      const add = document.createElement('button');
      add.type = 'button';
      add.className = 'secondary';
      add.textContent = 'Add block type';
      add.addEventListener('click', () => {
        list.append(blockCard({}));
        serialize();
      });
      editor.append(list, add);
    };

    const switcher = document.createElement('button');
    switcher.type = 'button';
    switcher.className = 'def-json-toggle';
    container.append(switcher);

    const readJson = () => {
      const parsed = JSON.parse(textarea.value.trim() || '{"blocks":[]}');
      return Array.isArray(parsed.blocks) ? parsed.blocks : [];
    };

    let jsonMode = false;
    const setMode = (toJson) => {
      if (toJson) {
        jsonMode = true;
        editor.hidden = true;
        textarea.hidden = false;
        if (hint) hint.hidden = false;
        switcher.textContent = 'Back to editor';
        textarea.focus();
        return;
      }
      let defs;
      try {
        defs = readJson();
      } catch {
        textarea.focus();
        return;
      }
      jsonMode = false;
      textarea.hidden = true;
      if (hint) hint.hidden = true;
      editor.hidden = false;
      switcher.textContent = 'Edit as JSON';
      render(defs);
    };
    switcher.addEventListener('click', () => setMode(!jsonMode));

    let defs = [];
    const source = textarea.value.trim();
    if (source) {
      try {
        defs = readJson();
      } catch {
        jsonMode = true;
      }
    }
    textarea.hidden = !jsonMode;
    if (hint) hint.hidden = !jsonMode;
    switcher.textContent = jsonMode ? 'Back to editor' : 'Edit as JSON';
    render(jsonMode ? [] : defs);
    editor.hidden = jsonMode;

    editor.addEventListener('input', serialize);
    editor.addEventListener('change', serialize);
    textarea.addEventListener('input', () => {
      if (!jsonMode) return;
      try {
        render(readJson());
      } catch {
        /* keep the editor as-is while the JSON is invalid */
      }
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
      const kind = form.querySelector('[name="kind"]');
      const config = form.querySelector('[data-blocks-config]');
      if (kind && config) {
        const toggle = () => { config.hidden = kind.value !== 'blocks'; };
        kind.addEventListener('change', toggle);
        toggle();
      }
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

    document.querySelectorAll('[data-content-rich]').forEach((group) => {
      if (group.dataset.contentBound) return;
      group.dataset.contentBound = 'true';
      bindRichEditor(group);
    });

    document.querySelectorAll('[data-content-blocks]').forEach((root) => {
      if (root.dataset.contentBound) return;
      root.dataset.contentBound = 'true';
      bindBlocks(root);
    });

    document.querySelectorAll('[data-blocks-config]').forEach((container) => {
      if (container.dataset.contentBound) return;
      container.dataset.contentBound = 'true';
      bindDefsEditor(container);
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
          csrf: form.querySelector('[name="csrf"]').value,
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

  const entryBulk = document.querySelector('[data-entry-bulk]');
  if (entryBulk) {
    const form = entryBulk.closest('form');
    const all = entryBulk.querySelector('[data-entry-select-all]');
    const buttons = entryBulk.querySelectorAll('[data-entry-bulk-apply]');
    const count = entryBulk.querySelector('[data-entry-bulk-count]');
    const boxes = () => [...form.querySelectorAll('[data-entry-check]')];
    const update = () => {
      const entries = boxes();
      const checked = entries.filter((box) => box.checked);
      buttons.forEach((button) => {
        button.disabled = !checked.length;
      });
      count.textContent = checked.length ? `${checked.length} selected` : '';
      all.checked = checked.length > 0 && checked.length === entries.length;
      all.indeterminate = checked.length > 0 && checked.length < entries.length;
    };
    all.addEventListener('change', () => {
      boxes().forEach((box) => {
        box.checked = all.checked;
      });
      update();
    });
    form.addEventListener('change', (event) => {
      if (event.target.matches('[data-entry-check]')) update();
    });
    window.addEventListener('pageshow', update);
    update();
  }
})();
