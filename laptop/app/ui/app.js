// The app's windows, as the address says: its own (#main, where there is no
// tray), or pairing with the short code from Box Desktop (#pair, or #untold
// after unpairing from a box that could not be reached).
// The words come from the app, in the laptop's language.
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
let words = {};

const closeWindow = () => window.__TAURI__.window.getCurrentWindow().close();

async function show() {
	const info = await invoke('info');
	words = info.words;
	document.documentElement.lang = navigator.language.startsWith('fr') ? 'fr' : 'en';
	$('version').textContent = `${words.version} ${info.version}`;
	if (location.hash === '#main') {
		for (const b of document.querySelectorAll('[data-press]')) b.textContent = b.dataset.press === 'open' ? words.open : words.open_desktop;
		$('more').setAttribute('aria-label', words.more);
		state(info);
		$('more').hidden = $('main').hidden = false;
		return;
	}
	$('title').textContent = words.title;
	$('lead').textContent = words.lead;
	$('go').textContent = words.pair_button;
	if (location.hash === '#untold') $('error').textContent = words.forget_not_told;
	$('pairing').hidden = false;
	$('code').focus();
}

$('pairing').addEventListener('submit', async (e) => {
	e.preventDefault();
	const code = $('code').value.trim();
	if (code.replace(/[^0-9a-z]/gi, '').length < 8) return;
	$('error').textContent = '';
	$('go').disabled = true;
	$('go').textContent = words.pairing;
	try {
		await invoke('pair', { code });
		$('code').value = '';
		closeWindow();
	} catch (err) {
		$('error').textContent = String(err);
	} finally {
		$('go').disabled = false;
		$('go').textContent = words.pair_button;
	}
});

// The app's own window: how it is now, and the menu behind the three dots.
let paired = false;
function state(info) {
	paired = info.paired;
	$('status').textContent = info.status;
	$('dot').classList.toggle('on', info.connected);
	$('pair-item').textContent = paired ? words.unpair : words.pair;
	for (const b of document.querySelectorAll('[data-press]')) b.disabled = !paired;
}

function menu(open) {
	$('menu').hidden = !open;
	$('more').setAttribute('aria-expanded', String(open));
	if (open) $('pair-item').focus();
}

$('more').addEventListener('click', (e) => {
	e.stopPropagation();
	menu($('menu').hidden);
});
document.addEventListener('click', () => menu(false));
document.addEventListener('keydown', (e) => {
	if ($('menu').hidden) return;
	if (e.key === 'Escape') {
		menu(false);
		$('more').focus();
	}
});

// The system asks for the password; cancelled there, nothing changes.
async function unpair() {
	$('main-error').textContent = '';
	$('more').disabled = true;
	try {
		if ((await invoke('unpair')) === 'NotTold') $('main-error').textContent = words.forget_not_told;
	} catch (err) {
		$('main-error').textContent = String(err);
	}
	$('more').disabled = false;
	state(await invoke('info'));
}
$('pair-item').addEventListener('click', () => (paired ? unpair() : invoke('press', { what: 'pair' })));


for (const b of document.querySelectorAll('[data-press]')) b.addEventListener('click', () => invoke('press', { what: b.dataset.press }));
if (location.hash === '#main') setInterval(async () => words.open && state(await invoke('info')), 2000);

show();
