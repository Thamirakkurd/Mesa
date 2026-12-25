//! Apps in which Mesa neither looks nor touches anything: banks, payment and passwords,
//! and whatever else the user has locked.

/// The app in front is locked. Its name follows, and nothing else is known of the page.
pub const LOCKED: &str = "locked/";

/// What a model is told in place of the page, if `activity` says that it is locked.
pub fn told(activity: &str) -> Option<String> {
    let name = activity.strip_prefix(LOCKED)?;
    Some(format!(
        "The app on the screen is {name}. The user has locked it for you: you cannot see or \
         touch it. You may open another app or go home. If the task needs {name}, say that it \
         is locked."
    ))
}

/// Why an app is locked from the start, if it is one of those. `name` is what the user sees.
pub fn kind(package: &str, name: &str) -> Option<&'static str> {
    // Words that mean this wherever they stand in a name.
    const BANK: [&str; 5] = ["bank", "banking", "banka", "banque", "banco"];
    // These take an ending: "بانکی کوردستان".
    const BANK_BEGINS: [&str; 3] = ["بانک", "بنك", "مصرف"];
    const PAYMENT: [&str; 24] = [
        "wallet",
        "pay",
        "payments",
        "paypal",
        "payoneer",
        "paysera",
        "paytm",
        "hawala",
        "qicard",
        "superqi",
        "psule",
        "revolut",
        "venmo",
        "zelle",
        "skrill",
        "neteller",
        "moneygram",
        "klarna",
        "binance",
        "coinbase",
        "metamask",
        "bybit",
        "okx",
        "kraken",
    ];
    const PASSWORDS: [&str; 14] = [
        "password",
        "passwords",
        "passkeys",
        "authenticator",
        "bitwarden",
        "1password",
        "keepass",
        "keepassdx",
        "keepassxc",
        "lastpass",
        "dashlane",
        "enpass",
        "nordpass",
        "authy",
    ];
    // Words that only mean it when they are the whole name.
    const NAMES: [(&str, &str); 14] = [
        ("fib", "Bank"),
        ("n26", "Bank"),
        ("monzo", "Bank"),
        ("tib online", "Bank"),
        ("cash app", "Payment"),
        ("qi", "Payment"),
        ("qi card", "Payment"),
        ("wise", "Payment"),
        ("neo", "Payment"),
        ("aps iraq", "Payment"),
        ("western union", "Payment"),
        ("proton pass", "Passwords"),
        ("aegis", "Passwords"),
        ("2fas auth", "Passwords"),
    ];
    let name = name.trim().to_lowercase();
    if let Some((_, kind)) = NAMES.iter().find(|(whole, _)| *whole == name) {
        return Some(kind);
    }
    let words = || {
        let shown = name.split(|c: char| !c.is_alphanumeric());
        shown.chain(package.split(['.', '_']))
    };
    let is_bank = |word: &str| {
        BANK.contains(&word)
            || BANK_BEGINS.iter().any(|begin| word.starts_with(begin))
            || word.ends_with("bank") && !["powerbank", "databank"].contains(&word)
    };
    let is_payment = |word: &str| {
        let ends = ["pay", "wallet", "cash", "hawala"];
        // "Display" ends so, too.
        PAYMENT.contains(&word)
            || ends
                .iter()
                .any(|end| word.len() > end.len() + 2 && word.ends_with(end))
                && !["display", "autopay", "replay"]
                    .iter()
                    .any(|not| word.ends_with(not))
    };
    if words().any(is_bank) {
        Some("Bank")
    } else if words().any(is_payment) {
        Some("Payment")
    } else if words().any(|word| PASSWORDS.contains(&word)) {
        Some("Passwords")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banks_payment_and_passwords_are_found() {
        for (package, name, why) in [
            ("com.example.one", "FIB", "Bank"),
            ("com.example.one", "First Iraqi Bank", "Bank"),
            ("com.example.one", "RTBank Mobile", "Bank"),
            ("com.example.one", "بانکی کوردستان", "Bank"),
            ("com.example.one", "کوردستان بانک", "Bank"),
            ("com.example.one", "FastPay Wallet", "Payment"),
            ("com.example.one", "AsiaPay", "Payment"),
            ("com.example.one", "ZainCash", "Payment"),
            ("com.example.one", "NassWallet", "Payment"),
            ("com.example.one", "e-Psule", "Payment"),
            (
                "com.google.android.apps.walletnfcrel",
                "Google Wallet",
                "Payment",
            ),
            (
                "com.google.android.apps.authenticator2",
                "Authenticator",
                "Passwords",
            ),
            ("com.x8bit.bitwarden", "Bitwarden", "Passwords"),
            ("com.example.mybank", "Mobil", "Bank"),
        ] {
            assert_eq!(kind(package, name).unwrap_or_default(), why, "{name}");
        }
    }

    #[test]
    fn other_apps_are_not() {
        for (package, name) in [
            ("com.google.android.youtube", "YouTube"),
            ("com.android.vending", "Google Play Store"),
            ("com.hihonor.display", "Display"),
            ("com.example.replay", "Replay"),
            ("com.example.game", "Cashier 3D"),
            ("com.whatsapp", "WhatsApp"),
            ("com.thamir.mesa", "Mesa"),
            ("com.example.power", "Powerbank"),
            ("com.wisecrack", "Wise Words"),
            ("com.example.spay", "Spa"),
        ] {
            assert_eq!(kind(package, name), None, "{name}");
        }
    }

    #[test]
    fn a_model_learns_that_it_cannot_see_the_page() {
        assert!(told("locked/FIB").unwrap().contains("is FIB."));
        assert_eq!(told("com.example/.Main"), None);
    }
}
