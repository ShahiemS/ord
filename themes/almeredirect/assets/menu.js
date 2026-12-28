(() => {
  const menus = document.querySelectorAll('.category-strip details');
  menus.forEach(d => d.addEventListener('toggle', () => {
    if (d.open) menus.forEach(o => { if (o !== d) o.open = false });
  }));
  const closeAll = () => menus.forEach(d => d.open = false);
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
})();
