(() => {
  const labels = {
    text: 'Text', email: 'Email', phone: 'Phone', number: 'Number', textarea: 'Textarea',
    select: 'Select', radio: 'Radio buttons', checkboxes: 'Checkboxes', date: 'Date',
    hidden: 'Hidden field', consent: 'Consent checkbox', heading: 'Heading', paragraph: 'Paragraph',
  };
  const newId = () => [...crypto.getRandomValues(new Uint8Array(16))]
    .map(value => value.toString(16).padStart(2, '0')).join('');
  const el = (tag, className, text) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  };
  document.querySelectorAll('[data-form-builder]').forEach(form => {
    const storage = form.querySelector('[data-form-fields]');
    const canvas = form.querySelector('[data-form-canvas]');
    const status = form.querySelector('[data-form-builder-status]');
    const save = form.querySelector('[data-form-save]');
    const count = form.querySelector('[data-form-count]');
    form.querySelector('[name="name"]').required = true;
    let initial;
    try {
      initial = JSON.parse(storage.value || '[]');
      if (!Array.isArray(initial)) throw new Error('Invalid fields');
    } catch {
      status.textContent = 'Unable to read the fields. Reload the page before editing.';
      return;
    }
    let dragged = null;
    let dirty = false;
    const fields = () => [...canvas.children].map(card => card.formField);
    const serialize = () => {
      storage.value = JSON.stringify(fields());
      count.textContent = `${canvas.children.length} / 64`;
      canvas.classList.toggle('forms-canvas--empty', canvas.children.length === 0);
    };
    const announce = message => { status.textContent = message; dirty = true; serialize(); };
    const nameFor = label => {
      const base = label.toLowerCase().normalize('NFKD').replace(/[\u0300-\u036f]/g, '')
        .replace(/[^a-z0-9]+/g, '_').replace(/^_+|_+$/g, '').replace(/^[^a-z]+/, '').slice(0, 48) || 'field';
      const names = new Set(fields().map(field => field.name));
      let name = base, n = 2;
      while (names.has(name)) name = `${base}_${n++}`;
      return name;
    };
    const add = (field, open = true) => {
      if (canvas.children.length >= 64) { status.textContent = 'A form can have at most 64 fields.'; return; }
      const card = el('details', 'forms-field-card');
      card.open = open;
      card.formField = field;
      const summary = el('summary', 'forms-field-summary');
      const handle = el('span', 'forms-drag', '::');
      handle.draggable = true;
      handle.title = 'Drag to reorder. Use the up/down buttons with a keyboard.';
      handle.setAttribute('aria-hidden', 'true');
      const title = el('strong', '', field.label || labels[field.kind]);
      const type = el('span', 'forms-field-type', `${labels[field.kind]} | ${field.width}%`);
      summary.append(handle, title, type);
      card.append(summary);
      const config = el('div', 'forms-field-config');
      const grid = el('div', 'forms-field-grid');
      const controls = {};
      const control = (key, label, kind = 'text', options = null) => {
        const wrap = el('label', 'forms-config-control');
        wrap.append(el('span', '', label));
        let input;
        if (kind === 'select') {
          input = el('select', 'site-select');
          options.forEach(([value, text]) => input.add(new Option(text, value)));
        } else if (kind === 'textarea') {
          input = el('textarea', 'content-textarea');
          input.rows = 3;
          wrap.classList.add('forms-config-wide');
        } else {
          input = el('input');
          input.type = kind;
        }
        input.id = `fb-${field.id}-${key}`;
        wrap.htmlFor = input.id;
        input.value = field[key] ?? '';
        if (kind === 'checkbox') { input.checked = !!field[key]; wrap.classList.add('content-checkbox'); }
        if (key === 'name') {
          input.required = true;
          input.pattern = '[a-z][a-z0-9_]{0,59}';
          input.maxLength = 60;
          input.spellcheck = false;
        }
        if (key === 'label') { input.required = true; input.maxLength = 500; }
        if (key === 'placeholder') input.maxLength = 500;
        if (key === 'help') input.maxLength = 2000;
        if (key === 'default_value') input.maxLength = 10000;
        if (key === 'min_length') { input.min = 0; input.max = 10000; input.step = 1; }
        if (key === 'max_length') { input.min = 1; input.max = 10000; input.step = 1; }
        if (['min', 'max'].includes(key)) input.step = 'any';
        input.addEventListener('input', () => {
          if (kind === 'checkbox') field[key] = input.checked;
          else if (['width', 'min_length', 'max_length'].includes(key)) field[key] = Number(input.value);
          else if (['min', 'max'].includes(key)) field[key] = input.value === '' ? null : Number(input.value);
          else field[key] = input.value;
          title.textContent = field.label || labels[field.kind];
          type.textContent = `${labels[field.kind]} | ${field.width}%`;
          dirty = true;
          serialize();
        });
        controls[key] = input;
        wrap.append(input);
        grid.append(wrap);
        return input;
      };
      control('label', field.kind === 'heading' ? 'Heading text' : 'Label');
      control('name', 'Unique field name');
      control('width', 'Field width', 'select', [['25', '25%'], ['50', '50%'], ['100', '100%']]);
      const required = control('required', 'Required', 'checkbox');
      const decorative = ['heading', 'paragraph'].includes(field.kind);
      if (decorative) { required.checked = false; required.disabled = true; field.required = false; }
      control('placeholder', 'Placeholder');
      control('help', 'Help text', 'textarea');
      const defaultValue = control('default_value', field.kind === 'paragraph' ? 'Paragraph text' : 'Default value (one per line for checkboxes)', 'textarea');
      if (field.kind === 'consent') {
        defaultValue.value = '';
        defaultValue.disabled = true;
        field.default_value = '';
        defaultValue.placeholder = 'Consent is never checked by default.';
      }
      if (['select', 'radio', 'checkboxes'].includes(field.kind)) {
        const wrap = el('label', 'forms-config-control forms-config-wide');
        wrap.append(el('span', '', 'Options (one value | Label per line)'));
        const input = el('textarea', 'content-textarea');
        input.rows = 5;
        input.maxLength = 40000;
        input.value = field.options.map(option => `${option.value} | ${option.label}`).join('\n');
        input.addEventListener('input', () => {
          field.options = input.value.split('\n').filter(line => line.trim()).map(line => {
            const index = line.indexOf('|');
            return index < 0 ? { value: line.trim(), label: line.trim() }
              : { value: line.slice(0, index).trim(), label: line.slice(index + 1).trim() };
          });
          dirty = true;
          serialize();
        });
        wrap.append(input);
        grid.append(wrap);
      }
      const validation = el('details', 'forms-validation');
      validation.append(el('summary', '', 'Validation rules'));
      const rules = el('div', 'forms-field-grid');
      const mainGrid = [...grid.children];
      control('min_length', 'Minimum length', 'number');
      control('max_length', 'Maximum length', 'number');
      control('rule', 'Allowed characters', 'select', [
        ['any', 'Any'], ['letters', 'Letters and spaces'], ['alphanumeric', 'Letters, numbers and spaces'], ['digits', 'Digits only'],
      ]);
      if (field.kind === 'number') { control('min', 'Minimum number', 'number'); control('max', 'Maximum number', 'number'); }
      if (field.kind === 'date') { control('min_date', 'Earliest date', 'date'); control('max_date', 'Latest date', 'date'); }
      [...grid.children].filter(child => !mainGrid.includes(child)).forEach(child => rules.append(child));
      validation.append(rules);
      config.append(grid, validation);
      const actions = el('div', 'forms-field-actions');
      const button = (text, action) => {
        const node = el('button', 'secondary', text);
        node.type = 'button';
        node.addEventListener('click', action);
        actions.append(node);
        return node;
      };
      button('Move up', () => {
        if (!card.previousElementSibling) return;
        canvas.insertBefore(card, card.previousElementSibling);
        announce(`${field.label} moved up.`);
      });
      button('Move down', () => {
        const next = card.nextElementSibling;
        if (!next) return;
        canvas.insertBefore(next, card);
        announce(`${field.label} moved down.`);
      });
      button('Duplicate field', () => {
        const copy = structuredClone(field);
        copy.id = newId();
        copy.name = nameFor(`${field.name}_copy`);
        add(copy);
        announce('Field duplicated.');
      });
      button('Remove field', () => {
        card.remove();
        announce(`${field.label} removed. Save the form to apply this change.`);
        form.querySelector('[data-form-add]').focus();
      });
      handle.addEventListener('dragstart', event => {
        dragged = card;
        event.dataTransfer.effectAllowed = 'move';
        event.dataTransfer.setData('text/plain', field.id);
        card.classList.add('forms-dragging');
      });
      handle.addEventListener('dragend', () => {
        card.classList.remove('forms-dragging');
        dragged = null;
        serialize();
      });
      card.addEventListener('dragover', event => {
        if (!dragged || dragged === card) return;
        event.preventDefault();
        const rect = card.getBoundingClientRect();
        canvas.insertBefore(dragged, event.clientY > rect.top + rect.height / 2 ? card.nextElementSibling : card);
      });
      card.addEventListener('drop', event => { event.preventDefault(); announce('Field order updated.'); });
      config.append(actions);
      card.append(config);
      canvas.append(card);
      serialize();
      if (open) controls.label.focus();
    };
    initial.forEach(field => add(field, false));
    form.querySelectorAll('[data-form-add]').forEach(button => {
      button.addEventListener('click', () => {
        const kind = button.dataset.formAdd;
        add({
          id: newId(), kind, name: nameFor(kind), label: labels[kind], placeholder: '', help: '',
          required: false, default_value: '', width: 100, min_length: 0,
          max_length: kind === 'textarea' || kind === 'paragraph' ? 10000 : 500,
          min: null, max: null, min_date: '', max_date: '', rule: 'any',
          options: ['select', 'radio', 'checkboxes'].includes(kind)
            ? [{ value: 'option_1', label: 'Option 1' }, { value: 'option_2', label: 'Option 2' }] : [],
        });
        announce(`${labels[kind]} added.`);
      });
    });
    form.addEventListener('input', () => { dirty = true; });
    form.addEventListener('submit', event => {
      serialize();
      const names = new Set();
      let duplicate = false;
      [...canvas.children].forEach(card => {
        const input = card.querySelector(`[id="fb-${card.formField.id}-name"]`);
        input.setCustomValidity(names.has(input.value) ? 'Use a unique field name.' : '');
        duplicate ||= names.has(input.value);
        names.add(input.value);
      });
      // Open collapsed sections before reporting validity so every invalid
      // control can receive focus, including nested validation settings.
      form.querySelectorAll('input, select, textarea').forEach(input => {
        if (input.checkValidity()) return;
        let section = input.closest('details');
        while (section) {
          section.open = true;
          section = section.parentElement.closest('details');
        }
      });
      if (duplicate || !form.reportValidity()) { event.preventDefault(); return; }
      dirty = false;
    });
    window.addEventListener('beforeunload', event => {
      if (!dirty) return;
      event.preventDefault();
      event.returnValue = '';
    });
    serialize();
    save.disabled = false;
  });
})();
