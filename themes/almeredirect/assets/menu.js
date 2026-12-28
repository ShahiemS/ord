(() => {
  const menus = document.querySelectorAll('.category-strip details');
  menus.forEach(d => d.addEventListener('toggle', () => {
    if (d.open) menus.forEach(o => { if (o !== d) o.open = false });
  }));
  const closeAll = () => menus.forEach(d => d.open = false);
  document.addEventListener('keydown', e => { if (e.key === 'Escape') closeAll() });
  document.addEventListener('click', e => { if (!e.target.closest('.category-strip')) closeAll() });
})();
