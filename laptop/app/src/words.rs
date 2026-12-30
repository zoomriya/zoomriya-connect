//! The app's words, in the laptop's language: English or French, as ZOOMRIYA
//! offers everywhere. Short and natural, never word for word.

use serde::Serialize;

/// Everything the tray and the pairing window say.
#[derive(Debug, Serialize)]
pub struct Words {
    pub connected: &'static str,
    pub looking: &'static str,
    pub trouble_network: &'static str,
    pub trouble_box: &'static str,
    pub trouble_path: &'static str,
    pub not_paired: &'static str,
    pub already_running: &'static str,
    pub open: &'static str,
    pub open_desktop: &'static str,
    pub pair: &'static str,
    pub unpair: &'static str,
    pub unpairing: &'static str,
    pub unpair_failed: &'static str,
    pub more: &'static str,
    pub quit: &'static str,
    /// Before the number.
    pub version: &'static str,
    pub title: &'static str,
    pub lead: &'static str,
    pub code: &'static str,
    pub pair_button: &'static str,
    pub pairing: &'static str,
    pub not_home: &'static str,
    pub wrong_code: &'static str,
    pub unreachable: &'static str,
    pub broken: &'static str,
    pub forget_not_told: &'static str,
}

const EN: Words = Words {
    connected: "Connected to your box",
    looking: "Looking for your box…",
    trouble_network: "No internet, or this network blocks ZOOMRIYA",
    trouble_box: "Your box does not answer. Is it on and online?",
    trouble_path: "No direct path from this network. Try another one.",
    not_paired: "Not paired with a box yet",
    already_running: "ZOOMRIYA Connect is already open on this laptop",
    open: "Open ZOOMRIYA",
    open_desktop: "Open Box Desktop",
    pair: "Pair with a box",
    unpair: "Unpair from this box",
    unpairing: "Unpairing…",
    unpair_failed: "Unpairing did not work. Try again.",
    more: "More",
    quit: "Quit ZOOMRIYA Connect",
    version: "Version",
    title: "Pair with your box",
    lead: "In Box Desktop, open Control Panel › Devices › Add a laptop, then type the code it shows. This laptop must be on your home network.",
    code: "Code",
    pair_button: "Pair",
    pairing: "Pairing…",
    not_home: "Pair at home: this laptop must be on the same network as the box.",
    wrong_code: "That code does not match. Check it on the box and type it again.",
    unreachable: "No box found on this network. Check that this laptop is on your home network, and that the box is on.",
    broken: "Pairing did not work. Try again.",
    forget_not_told: "Unpaired here, but the box could not be reached. Remove this laptop in Box Desktop: Control Panel › Devices.",
};

const FR: Words = Words {
    connected: "Connecté à votre boîtier",
    looking: "Recherche de votre boîtier…",
    trouble_network: "Pas d'Internet, ou ce réseau bloque ZOOMRIYA",
    trouble_box: "Votre boîtier ne répond pas. Est-il allumé et en ligne ?",
    trouble_path: "Aucune liaison directe depuis ce réseau. Essayez-en un autre.",
    not_paired: "Pas encore associé à un boîtier",
    already_running: "ZOOMRIYA Connect est déjà ouvert sur cet ordinateur",
    open: "Ouvrir ZOOMRIYA",
    open_desktop: "Ouvrir Box Desktop",
    pair: "Associer un boîtier",
    unpair: "Dissocier ce boîtier",
    unpairing: "Dissociation…",
    unpair_failed: "La dissociation n'a pas marché. Réessayez.",
    more: "Plus",
    quit: "Quitter ZOOMRIYA Connect",
    version: "Version",
    title: "Associer votre boîtier",
    lead: "Dans Box Desktop, ouvrez Panneau de configuration › Appareils › Ajouter un ordinateur, puis saisissez le code affiché. Cet ordinateur doit être sur le réseau de la maison.",
    code: "Code",
    pair_button: "Associer",
    pairing: "Association…",
    not_home: "Associez à la maison : cet ordinateur doit être sur le même réseau que le boîtier.",
    wrong_code: "Ce code ne correspond pas. Vérifiez-le sur le boîtier et saisissez-le à nouveau.",
    unreachable: "Aucun boîtier trouvé sur ce réseau. Vérifiez que cet ordinateur est sur le réseau de la maison et que le boîtier est allumé.",
    broken: "L'association n'a pas marché. Réessayez.",
    forget_not_told: "Dissocié sur cet ordinateur, mais le boîtier était injoignable. Retirez cet ordinateur dans Box Desktop : Panneau de configuration › Appareils.",
};

/// The words for the laptop's language, as macOS, Windows or Linux has it set.
pub fn for_this_laptop() -> &'static Words {
    for_locale(&sys_locale::get_locale().unwrap_or_default())
}

/// The words for a language such as `fr-CA`.
fn for_locale(locale: &str) -> &'static Words {
    let lang = locale.split(['-', '_', '.']).next().unwrap_or_default();
    if lang.eq_ignore_ascii_case("fr") {
        &FR
    } else {
        &EN
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn french_or_english() {
        for l in ["fr", "fr-CA", "fr_FR.UTF-8", "FR-fr"] {
            assert_eq!(for_locale(l).pair_button, FR.pair_button, "{l}");
        }
        for l in ["en-CA", "fy-NL", "de-DE", "C", ""] {
            assert_eq!(for_locale(l).pair_button, EN.pair_button, "{l}");
        }
    }
}
