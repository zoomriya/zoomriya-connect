// The app's window: pairing (the short code from Box Desktop, or forgetting
// the box), or uninstalling, as the address's #pair or #uninstall says.
// The words come from the app, in the laptop's language.
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
let words = {};

const closeWindow = () => window.__TAURI__.window.getCurrentWindow().close();

async function show() {
	const info = await invoke('info');
	words = info.words;
	document.documentElement.lang = navigator.language.startsWith('fr') ? 'fr' : 'en';
	if (location.hash === '#uninstall') {
		$('title').textContent = words.uninstall_title;
		$('uninstall-lead').textContent = words.uninstall_lead;
		$('uninstall-cancel').textContent = words.cancel;
		$('uninstall-go').textContent = words.uninstall_button;
		$('uninstall').hidden = false;
		return;
	}
	$('title').textContent = words.title;
	$('lead').textContent = words.lead;
	$('go').textContent = words.pair_button;
	$('forget').textContent = words.forget_button;
	$('cancel').textContent = words.cancel;
	ask(false);
	$('pairing').hidden = info.paired;
	$('paired').hidden = !info.paired;
	if (!info.paired) $('code').focus();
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

// The question is asked in the page: a Mac's window has no confirm().
function ask(sure) {
	$('paired-lead').textContent = sure ? words.forget_sure : words.paired_lead;
	$('cancel').hidden = !sure;
	$('forget').classList.toggle('primary', sure);
}

$('cancel').addEventListener('click', () => ask(false));
$('forget').addEventListener('click', async () => {
	if ($('cancel').hidden) return ask(true);
	const told = await invoke('forget');
	await show();
	$('forget-error').textContent = told ? '' : words.forget_not_told;
});

$('uninstall-cancel').addEventListener('click', closeWindow);
$('uninstall-go').addEventListener('click', async () => {
	$('uninstall-error').textContent = '';
	$('uninstall-go').disabled = $('uninstall-cancel').disabled = true;
	$('uninstall-go').textContent = words.uninstalling;
	try {
		await invoke('uninstall');
	} catch (err) {
		$('uninstall-error').textContent = String(err);
		$('uninstall-go').textContent = words.uninstall_button;
		$('uninstall-cancel').disabled = false;
	}
});

show();
