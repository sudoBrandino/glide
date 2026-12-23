// Plays the recording while it is on screen, unless the visitor prefers less motion or has paused it.
const video = document.getElementById('clip');
const button = document.getElementById('clip-button');
let wanted = !matchMedia('(prefers-reduced-motion: reduce)').matches;
let seen = false;
const update = () => (wanted && seen ? video.play().catch(() => {}) : video.pause());
const label = () => { button.textContent = wanted ? 'Pause' : 'Play'; };

button.addEventListener('click', () => { wanted = video.paused; label(); update(); });
new IntersectionObserver(([entry]) => { seen = entry.isIntersecting; update(); }, { threshold: 0.25 }).observe(video);
label();
button.hidden = false;
