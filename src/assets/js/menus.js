(() => {
  function slugify(text) {
    return text
      .toLowerCase()
      .trim()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-+|-+$/g, '')
      .replace(/^[0-9-]+/, '');
  }

  function enableMenuForm() {
    document.querySelectorAll('[data-menu-form]').forEach((form) => {
      if (form.dataset.menuBound) return;
      form.dataset.menuBound = 'true';
      const nameInput = form.querySelector('#menu-name');
      const slugInput = form.querySelector('#menu-slug');
      const list = form.querySelector('.menu-items');
      const template = form.querySelector('[data-menu-item-template]');
      const addButton = form.querySelector('[data-menu-add]');
      const maxItems = Number(list.dataset.maxItems);
      let manualSlug = slugInput.value !== '' && slugInput.value !== slugify(nameInput.value);
      let dragging = null;
      let nestTarget = null;
      const MAX_DEPTH = 2;
      const canNest = (cards, index, depth) => {
        if (index === 0 || depth === String(MAX_DEPTH)) return false;
        if (depth === '0') return true;
        for (let i = index - 1; i >= 0; i--) {
          if (cards[i].dataset.depth !== String(MAX_DEPTH)) {
            return cards[i].dataset.depth === '1';
          }
        }
        return false;
      };
      const clearNest = () => {
        nestTarget?.classList.remove('drop-nest');
        nestTarget = null;
      };
      const items = () => Array.from(list.querySelectorAll('.menu-item'));
      const closePickers = () => {
        list.querySelectorAll('[data-menu-toggle]').forEach((toggle) => {
          toggle.setAttribute('aria-expanded', 'false');
          toggle.closest('.menu-link-field').querySelector('.menu-link-panel').hidden = true;
        });
      };
      const sync = () => {
        const cards = items();
        cards.forEach((item, index) => {
          item.querySelectorAll('[name]').forEach((input) => {
            input.name = input.name.replace(/_\d+$/, `_${index}`);
          });
          const label = item.querySelector('[data-menu-label]').value.trim();
          const link = item.querySelector('[data-menu-link]');
          item.querySelector('.menu-item-num').textContent = String(index + 1).padStart(2, '0');
          item.querySelector('[data-menu-item-title]').textContent = label || 'New item';
          item.querySelector('[data-menu-item-source]').textContent = link.value ? 'Collection entry' : 'Custom link';
          item.querySelector('[data-menu-url]').hidden = link.value !== '';
          item.querySelector('[data-menu-link-label]').id = `menu-link-label-${index}`;
          item.querySelector('[data-menu-current]').id = `menu-current-${index}`;
          item.querySelector('[data-menu-toggle]').setAttribute('aria-labelledby', `menu-link-label-${index} menu-current-${index}`);
          item.querySelectorAll('[data-menu-move]').forEach((button) => {
            button.hidden = false;
            button.disabled = button.dataset.menuMove === 'up' ? index === 0 : index === cards.length - 1;
          });
          const depthInput = item.querySelector('[data-menu-depth]');
          item.dataset.depth = depthInput.value;
          const indentButton = item.querySelector('[data-menu-indent]');
          indentButton.hidden = false;
          indentButton.disabled = !canNest(cards, index, depthInput.value);
          const outdentButton = item.querySelector('[data-menu-outdent]');
          outdentButton.hidden = false;
          outdentButton.disabled = depthInput.value === '0';
          item.querySelector('[data-menu-remove]').hidden = false;
        });
        const count = cards.filter((item) => item.querySelector('[data-menu-label]').value.trim()).length;
        form.querySelector('[data-menu-count]').textContent = `${count} ${count === 1 ? 'item' : 'items'}`;
        form.querySelector('[data-menu-token]').textContent = `{{menu:${slugInput.value.trim() || 'your-slug'}}}`;
        addButton.hidden = false;
        addButton.disabled = cards.length >= maxItems;
        addButton.title = addButton.disabled ? `Maximum ${maxItems} items per menu` : '';
      };
      const blocksOf = (cards) => {
        const blocks = [];
        cards.forEach((card) => {
          const last = blocks[blocks.length - 1];
          if (card.dataset.depth !== '0' && last) last.push(card);
          else blocks.push([card]);
        });
        return blocks;
      };
      const blockOf = (item) => {
        const cards = items();
        const depth = Number(item.dataset.depth);
        const block = [item];
        for (let i = cards.indexOf(item) + 1; i < cards.length && Number(cards[i].dataset.depth) > depth; i++) {
          block.push(cards[i]);
        }
        return block;
      };
      const move = (item, direction) => {
        const blocks = blocksOf(items());
        const mine = blocks.find((block) => block.includes(item));
        const other = blocks[blocks.indexOf(mine) + (direction === 'up' ? -1 : 1)];
        if (!other) return;
        const anchor = direction === 'up' ? other[0] : other[other.length - 1].nextSibling;
        blockOf(item).forEach((el) => list.insertBefore(el, anchor));
        sync();
      };
      if (items().length > 1) {
        items().filter((item) => item.hasAttribute('data-empty')).forEach((item) => item.remove());
      }
      sync();

      form.addEventListener('input', (event) => {
        if (event.target === slugInput) manualSlug = true;
        if (event.target === nameInput) {
          if (slugInput.hasAttribute('data-slug-auto') && !manualSlug) {
            slugInput.value = slugify(nameInput.value).slice(0, 60);
          }
          form.querySelector('[data-menu-heading]').textContent = nameInput.value.trim() || 'New menu';
        }
        const field = event.target.closest('.menu-link-field');
        if (event.target.matches('[data-menu-search]') && field) {
          const query = event.target.value.trim().toLowerCase();
          const options = Array.from(field.querySelectorAll('[data-value]'));
          options.forEach((option) => {
            const text = `${option.dataset.menuCollection || ''} ${option.textContent}`.toLowerCase();
            option.hidden = option.dataset.value !== '' && !text.includes(query);
          });
          let group = null;
          field.querySelector('.menu-link-options').childNodes.forEach((child) => {
            if (child.nodeType !== Node.ELEMENT_NODE) return;
            if (child.classList.contains('menu-link-group')) {
              group = child;
              group.hidden = true;
            } else if (group && !child.hidden) {
              group.hidden = false;
            }
          });
          field.querySelector('[data-menu-no-results]').hidden = options.some((option) => option.dataset.value && !option.hidden);
        }
        sync();
      });
      form.addEventListener('click', (event) => {
        const button = event.target.closest('button');
        if (!button) return;
        if (button.matches('[data-menu-add]')) {
          if (items().length >= maxItems) return;
          const item = template.content.firstElementChild.cloneNode(true);
          list.append(item);
          item.open = true;
          sync();
          item.querySelector('[data-menu-label]').focus();
        } else if (button.matches('[data-menu-remove]')) {
          const item = button.closest('.menu-item');
          const next = item.nextElementSibling?.matches('.menu-item') ? item.nextElementSibling : item.previousElementSibling;
          item.remove();
          sync();
          (next?.querySelector('summary') || addButton).focus();
        } else if (button.matches('[data-menu-move]')) {
          move(button.closest('.menu-item'), button.dataset.menuMove);
          button.closest('.menu-item').querySelector('[data-menu-drag]').focus();
        } else if (button.matches('[data-menu-indent]')) {
          const item = button.closest('.menu-item');
          const depth = item.querySelector('[data-menu-depth]');
          depth.value = String(Math.min(Number(depth.value) + 1, MAX_DEPTH));
          sync();
          item.querySelector('[data-menu-indent]').focus();
        } else if (button.matches('[data-menu-outdent]')) {
          const item = button.closest('.menu-item');
          const depth = item.querySelector('[data-menu-depth]');
          depth.value = String(Math.max(0, Number(depth.value) - 1));
          sync();
          item.querySelector('[data-menu-outdent]').focus();
        } else if (button.matches('[data-menu-drag]')) {
          event.preventDefault();
        } else if (button.matches('[data-menu-toggle]')) {
          const open = button.getAttribute('aria-expanded') === 'true';
          closePickers();
          if (open) return;
          const field = button.closest('.menu-link-field');
          field.querySelector('.menu-link-panel').hidden = false;
          button.setAttribute('aria-expanded', 'true');
          const search = field.querySelector('[data-menu-search]');
          search.value = '';
          search.dispatchEvent(new Event('input', { bubbles: true }));
          search.focus();
        } else if (button.matches('[data-value]')) {
          const field = button.closest('.menu-link-field');
          field.querySelector('[data-menu-link]').value = button.dataset.value;
          field.querySelector('[data-menu-current]').textContent = button.dataset.menuOptionLabel || button.textContent;
          field.querySelectorAll('[data-value]').forEach((option) => {
            option.setAttribute('aria-selected', String(option === button));
          });
          closePickers();
          sync();
          field.querySelector('[data-menu-toggle]').focus();
        }
      });
      form.addEventListener('keydown', (event) => {
        const handle = event.target.closest('[data-menu-drag]');
        if (handle && event.altKey && ['ArrowUp', 'ArrowDown'].includes(event.key)) {
          event.preventDefault();
          move(handle.closest('.menu-item'), event.key === 'ArrowUp' ? 'up' : 'down');
          handle.focus();
        }
        const field = event.target.closest('.menu-link-field');
        if (!field || field.querySelector('.menu-link-panel').hidden) return;
        if (event.key === 'Escape') {
          event.preventDefault();
          event.stopPropagation();
          closePickers();
          field.querySelector('[data-menu-toggle]').focus();
        } else if (['ArrowDown', 'ArrowUp'].includes(event.key)) {
          event.preventDefault();
          const options = Array.from(field.querySelectorAll('[data-value]')).filter((option) => !option.hidden);
          const index = options.indexOf(document.activeElement);
          const next = index < 0 ? 0 : Math.max(0, Math.min(options.length - 1, index + (event.key === 'ArrowDown' ? 1 : -1)));
          options[next]?.focus();
        }
      });
      document.addEventListener('click', (event) => {
        if (!event.target.closest('.menu-link-field')) closePickers();
      });
      list.addEventListener('dragstart', (event) => {
        const handle = event.target.closest('[data-menu-drag]');
        if (!handle) {
          event.preventDefault();
          return;
        }
        dragging = handle.closest('.menu-item');
        closePickers();
        event.dataTransfer.effectAllowed = 'move';
        event.dataTransfer.setData('text/plain', '');
        dragging.classList.add('dragging');
      });
      list.addEventListener('dragover', (event) => {
        if (!dragging) return;
        event.preventDefault();
        const over = event.target.closest('.menu-item');
        const block = blockOf(dragging);
        clearNest();
        if (!over || block.includes(over)) return;
        const rect = over.getBoundingClientRect();
        if (block.length === 1 && event.clientX - rect.left > 44) {
          nestTarget = over;
          over.classList.add('drop-nest');
          return;
        }
        const anchor = event.clientY > rect.top + rect.height / 2 ? over.nextSibling : over;
        block.forEach((el) => list.insertBefore(el, anchor));
      });
      list.addEventListener('drop', (event) => {
        if (!dragging) return;
        event.preventDefault();
        const depth = dragging.querySelector('[data-menu-depth]');
        if (nestTarget) {
          depth.value = String(Math.min(Number(nestTarget.dataset.depth) + 1, MAX_DEPTH));
          list.insertBefore(dragging, nestTarget.nextSibling);
        } else if (blockOf(dragging).length === 1) {
          const prev = dragging.previousElementSibling;
          const next = dragging.nextElementSibling;
          if (!prev?.classList.contains('menu-item')) {
            depth.value = '0';
          } else if (next?.classList.contains('menu-item')) {
            depth.value = String(
              Math.min(Number(next.dataset.depth), Number(prev.dataset.depth) + 1, MAX_DEPTH)
            );
          } else {
            depth.value = String(
              Math.min(Number(prev.dataset.depth) + 1, Number(depth.value), MAX_DEPTH)
            );
          }
        }
        clearNest();
        sync();
      });
      list.addEventListener('dragend', () => {
        dragging?.classList.remove('dragging');
        dragging = null;
        clearNest();
        sync();
      });
      form.addEventListener('submit', sync);
    });
  }

  enableMenuForm();
  document.addEventListener('htmx:afterSwap', enableMenuForm);
})();
