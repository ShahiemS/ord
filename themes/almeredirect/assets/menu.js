(() => {
  const menus = document.querySelectorAll('.category-strip details');
  const panel = document.getElementById('header-menu');
  const buttons = document.querySelectorAll('[data-menu]');
  menus.forEach(d => d.addEventListener('toggle', () => {
    if (!d.open) return;
    menus.forEach(o => { if (o !== d) o.open = false });
    if (panel) panel.classList.add('hidden');
    buttons.forEach(b => b.setAttribute('aria-expanded', 'false'));
  }));
  const closeAll = () => menus.forEach(d => d.open = false);
  buttons.forEach(b => b.addEventListener('click', () => {
    if (b.getAttribute('aria-expanded') !== 'true') closeAll();
  }));
  document.addEventListener('keydown', e => { if (e.key === 'Escape') closeAll() });
  document.addEventListener('click', e => { if (!e.target.closest('.category-strip')) closeAll() });
  const filters = document.querySelector('.aside-filters');
  if (filters) {
    const desktop = matchMedia('(min-width:1024px)');
    const sync = () => { if (desktop.matches) filters.open = true };
    sync();
    desktop.addEventListener('change', sync);
    if (!desktop.matches) filters.open = false;
  }
  document.querySelectorAll('[data-slider-prev],[data-slider-next]').forEach(btn =>
    btn.addEventListener('click', () => {
      const slider = btn.closest('section')?.querySelector('.ad-cat-slider');
      if (slider) slider.scrollBy({ left: (btn.hasAttribute('data-slider-next') ? 1 : -1) * slider.clientWidth * 0.8, behavior: 'smooth' });
    }));
  document.querySelectorAll('.ad-cat-slider').forEach(slider => {
    let start = null, moved = false;
    slider.addEventListener('pointerdown', e => {
      if (e.pointerType === 'touch' || e.button !== 0) return;
      start = { x: e.clientX, left: slider.scrollLeft };
      moved = false;
    });
    slider.addEventListener('pointermove', e => {
      if (!start) return;
      const dx = e.clientX - start.x;
      if (!moved && Math.abs(dx) > 5) {
        moved = true;
        slider.classList.add('ad-dragging');
        slider.setPointerCapture(e.pointerId);
        getSelection()?.removeAllRanges();
      }
      if (moved) slider.scrollLeft = start.left - dx;
    });
    const stop = () => { start = null; slider.classList.remove('ad-dragging') };
    slider.addEventListener('pointerup', () => { stop(); setTimeout(() => moved = false) });
    slider.addEventListener('pointercancel', stop);
    slider.addEventListener('lostpointercapture', stop);
    slider.addEventListener('dragstart', e => e.preventDefault());
    slider.addEventListener('click', e => { if (moved) { moved = false; e.preventDefault(); e.stopPropagation() } }, true);
  });
  // Split a combined "street, postcode" address into two lines (postcode pattern only).
  document.querySelectorAll('.ad-address').forEach(el => {
    if (!el.querySelector('br')) {
      el.innerHTML = el.innerHTML.replace(/,\s*(\d{4}\s?[A-Za-z]{2}\b)/, '<br>$1');
    }
  });
})();
