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
    pub quit: &'static str,
    pub title: &'static str,
    pub lead: &'static str,
    pub code: &'static str,
    pub pair_button: &'static str,
    pub pairing: &'static str,
    pub paired_lead: &'static str,
    pub forget_button: &'static str,
    pub forget_sure: &'static str,
    pub cancel: &'static str,
    pub not_home: &'static str,
    pub wrong_code: &'static str,
    pub unreachable: &'static str,
    pub broken: &'static str,
    pub uninstall: &'static str,
    pub uninstall_title: &'static str,
    pub uninstall_lead: &'static str,
    pub uninstall_button: &'static str,
    pub uninstalling: &'static str,
    pub uninstall_failed: &'static str,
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
    pair: "Pair with a box…",
    quit: "Quit ZOOMRIYA Connect",
    title: "Pair with your box",
    lead: "In Box Desktop, open Control Panel › Devices › Add a laptop, then type the code it shows. This laptop must be on your home network.",
    code: "Code",
    pair_button: "Pair",
    pairing: "Pairing…",
    paired_lead: "This laptop is paired with your box. To pair it with another box, forget this one first.",
    forget_button: "Forget this box",
    forget_sure: "Forget this box? This laptop stops reaching it, and the box forgets this laptop.",
    cancel: "Cancel",
    not_home: "Pair at home: this laptop must be on the same network as the box.",
    wrong_code: "That code does not match. Check it on the box and type it again.",
    unreachable: "No box found on this network. Check that this laptop is on your home network, and that the box is on.",
    broken: "Pairing did not work. Try again.",
    uninstall: "Uninstall ZOOMRIYA Connect…",
    uninstall_title: "Uninstall ZOOMRIYA Connect",
    uninstall_lead: "This removes the app and its keys from this laptop, and your box forgets this laptop. To use ZOOMRIYA here again, install the app and pair again.",
    uninstall_button: "Uninstall",
    uninstalling: "Uninstalling…",
    uninstall_failed: "The app could not remove itself. Remove it as you remove other apps.",
    forget_not_told: "Forgotten here, but the box could not be reached. Remove this laptop in Box Desktop: Control Panel › Devices.",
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
    pair: "Associer un boîtier…",
    quit: "Quitter ZOOMRIYA Connect",
    title: "Associer votre boîtier",
    lead: "Dans Box Desktop, ouvrez Panneau de configuration › Appareils › Ajouter un ordinateur, puis saisissez le code affiché. Cet ordinateur doit être sur le réseau de la maison.",
    code: "Code",
    pair_button: "Associer",
    pairing: "Association…",
    paired_lead: "Cet ordinateur est associé à votre boîtier. Pour l'associer à un autre, oubliez d'abord celui-ci.",
    forget_button: "Oublier ce boîtier",
    forget_sure: "Oublier ce boîtier ? Cet ordinateur n'y accède plus, et le boîtier l'oublie aussi.",
    cancel: "Annuler",
    not_home: "Associez à la maison : cet ordinateur doit être sur le même réseau que le boîtier.",
    wrong_code: "Ce code ne correspond pas. Vérifiez-le sur le boîtier et saisissez-le à nouveau.",
    unreachable: "Aucun boîtier trouvé sur ce réseau. Vérifiez que cet ordinateur est sur le réseau de la maison et que le boîtier est allumé.",
    broken: "L'association n'a pas marché. Réessayez.",
    uninstall: "Désinstaller ZOOMRIYA Connect…",
    uninstall_title: "Désinstaller ZOOMRIYA Connect",
    uninstall_lead: "L'application et ses clés sont retirées de cet ordinateur, et votre boîtier oublie cet ordinateur. Pour réutiliser ZOOMRIYA ici, réinstallez l'application et associez-la à nouveau.",
    uninstall_button: "Désinstaller",
    uninstalling: "Désinstallation…",
    uninstall_failed: "L'application n'a pas pu se retirer. Retirez-la comme les autres applications.",
    forget_not_told: "Oublié sur cet ordinateur, mais le boîtier était injoignable. Retirez cet ordinateur dans Box Desktop : Panneau de configuration › Appareils.",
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
