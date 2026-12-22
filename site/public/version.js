// Names the newest release under the download buttons.
const release = await fetch('/release.json').then((r) => (r.ok ? r.json() : {})).catch(() => ({}));
if (release.version) document.getElementById('version').textContent = `See what’s new in ${release.version}`;
