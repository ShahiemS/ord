// Ord SEO — binds the SERP and social share previews in the entry editor to
// the plugin's fields. Loaded by the host via `editor_assets` in plugin.toml;
// served from /plugins/ord-seo/assets/editor.js.
(() => {
  function validMediaUrl(url) {
    return typeof url === 'string' && /^\/uploads\/[a-f0-9]{64}\/[a-z0-9_.-]+$/i.test(url);
  }

  function thumbnailUrl(url) {
    return validMediaUrl(url) && /\.(png|jpe?g|webp|gif)$/i.test(url)
      ? `/uploads/${url.split('/')[2]}/thumbnail` : '';
  }

  function enablePreviews() {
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
  }

  enablePreviews();
  document.addEventListener('htmx:afterSwap', enablePreviews);
})();
