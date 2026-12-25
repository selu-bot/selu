/// Minimal server-side i18n for what the server itself words: cards,
/// notifications, activity entries and command replies.
///
/// The web UI and the app have their own translations for everything they
/// show themselves.
///
/// Usage:
///   use crate::i18n::t;
///   let msg = t("de", "approval.card_title");
use std::collections::HashMap;
use std::sync::LazyLock;

/// Keys of the words core gives the looks it plans on its own.
pub mod wakeup {
    pub const FIRST_LOOK: &str = "wakeup.first_look";
    /// `{title}`: something in the calendar that begins soon.
    pub const COMING_UP: &str = "wakeup.coming_up";
    /// `{name}`, `{label}`, `{date}`: a day of someone that comes round.
    pub const COMING_UP_DATE: &str = "wakeup.coming_up_date";
    /// `{title}`: something to do whose time has come.
    pub const DUE: &str = "wakeup.due";
    pub const DAY_START: &str = "wakeup.day_start";
    pub const LOOKING_AROUND: &str = "wakeup.looking_around";
    pub const AFTERNOON: &str = "wakeup.afternoon";
    pub const CATCH_UP: &str = "wakeup.catch_up";
    pub const BIRTHDAY: &str = "wakeup.birthday";
}

/// All server-side translations. Add new keys here.
///
/// Convention: same dot-separated keys as the web UI where possible,
/// prefixed with the section (e.g. `approval.`, `chat.`).
static TRANSLATIONS: LazyLock<HashMap<&'static str, HashMap<&'static str, &'static str>>> =
    LazyLock::new(|| {
        let mut m: HashMap<&str, HashMap<&str, &str>> = HashMap::new();

        // ── English ──────────────────────────────────────────────────────
        let mut en = HashMap::new();
        en.insert("approval.action", "Action: {tool}");
        en.insert("approval.with_file", "File");
        en.insert("approval.with_files", "Files");
        en.insert(
            "learning.rule_title",
            "Shall I stop telling you about {what}?",
        );
        en.insert(
            "learning.rule_body_less",
            "You said \"less like this\" {times} times about {what}.",
        );
        en.insert("learning.rule_body_aside", "I told you about {what} {shown} times, and you put it aside {aside} times without opening it.");
        en.insert(
            "learning.rule_why",
            "I noticed a habit and would rather ask than guess.",
        );
        en.insert("learning.rule_yes", "Yes, stop");
        en.insert("learning.rule_digest", "Only in briefings");
        en.insert("learning.rule_no", "No, keep telling me");
        en.insert("learning.shown_stop", "Nothing about {what}");
        en.insert("learning.shown_digest", "{what}: only in briefings");
        en.insert("learning.shown_boost", "More about {what}");
        en.insert(
            "learning.activity_stop",
            "Learned: I no longer tell you about {what}.",
        );
        en.insert(
            "learning.activity_digest",
            "Learned: I tell you about {what} only in briefings.",
        );
        en.insert(
            "learning.activity_boost",
            "Learned: you usually take up what I tell you about {what}, so I keep it coming.",
        );
        en.insert("learning.week_title", "How did I do this week?");
        en.insert("learning.week_told", "This week I told you {told} things.");
        en.insert("learning.week_told_one", "This week I told you one thing.");
        en.insert("learning.week_opened", "You opened {n}");
        en.insert("learning.week_acted", "acted on {n}");
        en.insert("learning.week_put_aside", "put {n} aside");
        en.insert("learning.week_not_looked_at", "{n} went by unseen");
        en.insert(
            "learning.week_less",
            "You said \"less like this\" {n} times.",
        );
        en.insert(
            "learning.week_ask",
            "Was that about right? Tell me what I should do differently.",
        );
        en.insert(
            "learning.week_why",
            "Once a week I look back, so you can steer me.",
        );
        en.insert("learning.week_reply", "Tell me what to change");
        en.insert(
            "health.why",
            "I would rather tell you than stay quiet without you knowing why.",
        );
        en.insert(
            "health.cannot_read.title",
            "I can't read “{name}” at the moment",
        );
        en.insert(
            "health.cannot_read.body",
            "For some hours now I have not been able to look at this, so I may be missing what arrives there. Have a look under Your Selu → What I watch: it may need to be set up again.",
        );
        en.insert(
            "health.not_looked_at.title",
            "I have fallen behind on “{name}”",
        );
        en.insert(
            "health.not_looked_at.body",
            "I should have looked at this hours ago and have not managed to, so I may be missing what arrives there. Restarting Selu usually helps.",
        );
        en.insert(
            "health.cannot_judge.title",
            "I can't go through what came in right now",
        );
        en.insert(
            "health.cannot_judge.body",
            "{count} new things are waiting because I can't reach the AI service I think with. Nothing is lost: I go through them as soon as it answers again. If this goes on, have a look at the AI service under System.",
        );
        en.insert("health.stopped.title", "I have stopped looking around");
        en.insert(
            "health.stopped.body",
            "Something in me has got stuck, so I am not noticing new things at the moment. Restarting Selu usually fixes it.",
        );
        en.insert("decisions.reason.told", "I told you: {title}");
        en.insert(
            "decisions.reason.in_summary",
            "It was part of a summary: {title}",
        );
        en.insert(
            "decisions.reason.kept_card",
            "I kept it for your next summary.",
        );
        en.insert(
            "decisions.reason.kept",
            "It can wait until your next summary.",
        );
        en.insert(
            "decisions.reason.not_told",
            "I did not think you needed to hear about this.",
        );
        en.insert("decisions.reason.looking", "I am still looking at this.");
        en.insert(
            "decisions.reason.marked_low",
            "Where it came from, it was marked as unimportant.",
        );
        en.insert(
            "decisions.reason.asked_never",
            "You asked me not to tell you about this.",
        );
        en.insert(
            "decisions.reason.asked_summary",
            "You asked to hear about this only in the summary.",
        );
        en.insert(
            "decisions.reason.not_judged",
            "I could not look at it properly yet, so I kept it for your next summary.",
        );
        en.insert(
            "decisions.reason.kept_private",
            "Only an AI on your own machine may read this, and there is none.",
        );
        en.insert(
            "decisions.lesson.more_of",
            "Tell me about things like “{what}”.",
        );
        en.insert("decisions.lesson.more", "Tell me about things like this.");
        en.insert(
            "decisions.lesson.less_of",
            "I don't need to hear about things like “{what}”.",
        );
        en.insert(
            "decisions.lesson.less",
            "I don't need to hear about things like this.",
        );
        en.insert(
            "decisions.card.body",
            "{what}, from {from}. I had not told you about it.",
        );
        en.insert(
            "decisions.card.body_plain",
            "I had not told you about this.",
        );
        en.insert(
            "decisions.card.why",
            "You said I should have told you about this.",
        );
        en.insert("connection.card_title", "{skill} needs to be linked again");
        en.insert(
            "connection.card_why",
            "I can't use this until it is linked again, so I stopped trying.",
        );
        en.insert("connection.card_action", "Link again");
        en.insert("connection.paused_title", "{skill} is paused for now");
        en.insert(
            "connection.paused_body",
            "There is nothing you need to do. I'll carry on by myself as soon as the pause is over.",
        );
        en.insert(
            "connection.paused_why",
            "I can't use this for a while, so I stopped trying until then.",
        );
        en.insert("connection.reason.logged_out", "You were signed out there.");
        en.insert(
            "connection.reason.removed",
            "The link to your Selu was removed there.",
        );
        en.insert("connection.reason.banned", "The account was blocked there.");
        en.insert(
            "connection.reason.temporarily_banned",
            "The account is blocked there for a while.",
        );
        en.insert("connection.reason.expired", "The sign-in has run out.");
        en.insert(
            "connection.reason.other",
            "Something changed on the other side.",
        );
        en.insert(
            "trust.recipient_title",
            "Shall I just do this for {name} from now on?",
        );
        en.insert("trust.recipient_body", "You have said yes to \"{what}\" for {name} {times} times. If you like, I do it for {name} without asking from now on and tell you afterwards — you can always take it back. For everyone else I keep asking.");
        en.insert("approval.card_send", "Send");
        en.insert("trust.offer_title", "Shall I just do this from now on?");
        en.insert("trust.offer_body", "You have said yes to \"{what}\" {times} times. If you like, I do it without asking from now on and tell you afterwards — you can always take it back.");
        en.insert(
            "trust.offer_why",
            "You keep saying yes to this, so I ask once.",
        );
        en.insert("trust.offer_yes", "Yes, just do it");
        en.insert("trust.offer_no", "No, keep asking");
        en.insert(
            "trust.activity_yes",
            "Learned: I do this without asking from now on.",
        );
        en.insert(
            "trust.activity_withdrawn",
            "Learned: I ask again before I do this.",
        );
        en.insert(
            "rule.card_body",
            "You asked me to tell you about this: “{rule}”",
        );
        en.insert("rule.card_why", "You asked to be told about this.");
        en.insert("lock_screen.time_to_go", "Time to go");
        en.insert("approval.card_title", "May I do this?");
        en.insert("approval.card_title_several", "May I do these?");
        en.insert(
            "approval.card_why",
            "This changes something, so I ask you first.",
        );
        en.insert("approval.card_allow", "Allow");
        en.insert("approval.card_deny", "Not now");
        en.insert("command.offer_title", "Tap to do this");
        en.insert("command.offer_title_unlock", "Unlock your phone to do this");
        en.insert(
            "conversation.cannot_be_deleted",
            "This chat is always here for you, so it can't be deleted.",
        );
        en.insert("chat.tool.using", "Using {tool}...");
        en.insert("chat.tool.preparing", "Preparing {tool}...");
        en.insert("chat.thinking", "Thinking...");
        en.insert("chat.still_working", "Still working on it (step {step})...");
        en.insert("chat.wrapping_up", "Putting together what I have so far...");
        en.insert(
            "chat.paused.not_done",
            "I've been at this for a while and I'm not done yet, so I'm stopping here for now. What I've done so far is kept — say “go on” and I'll continue from there.",
        );
        en.insert(
            "chat.paused.stuck",
            "I keep running into the same problem and I'm not getting any further, so I'm stopping here. What I've done so far is kept. Tell me how you'd like me to go on — or say “go on” and I'll try once more.",
        );
        en.insert("artifact.generated_files", "Generated files:");
        en.insert("chat.image_only_sent", "[Image sent]");
        en.insert("chat.image_attached_note", "[Image attached]");
        en.insert(
            "error.image_processing_unavailable",
            "I couldn't process the image just now. Please try again. If it still doesn't work, describe the image briefly and I'll help right away.",
        );
        en.insert(
            "image.model_not_configured",
            "Image creation isn't enabled yet. Ask your admin to set an image model in Settings.",
        );
        en.insert(
            "image.intent_ambiguous",
            "Do you want me to edit the image you sent, or create a brand new one?",
        );
        en.insert(
            "image.edit_requires_image",
            "Please send an image first, then tell me how you'd like it edited.",
        );
        en.insert("image.generated_ready", "Done. I created an image for you.");
        en.insert("image.edited_ready", "Done. I edited your image.");

        // ── Commands ─────────────────────────────────────────────────
        en.insert("cmd.unknown", "I don't know the command `{cmd}`.");
        en.insert("cmd.help.title", "Here is what you can do with commands:");
        en.insert(
            "cmd.help.footer",
            "You can also just ask me in your own words.",
        );
        en.insert(
            "cmd.catalog.help.description",
            "Show the available commands",
        );

        // ── Remind commands ──────────────────────────────────────

        // ── Schedule list extras ─────────────────────────────────

        en.insert(
            "wakeup.first_look",
            "A first look at what your phone shares",
        );
        en.insert("wakeup.coming_up", "Coming up: {title}");
        en.insert(
            "wakeup.coming_up_date",
            "Coming up: {name} — {label} on {date}",
        );
        en.insert("wakeup.due", "Due: {title}");
        en.insert("wakeup.day_start", "Start of the day");
        en.insert("wakeup.looking_around", "Looking around");
        en.insert("wakeup.afternoon", "Afternoon briefing");
        en.insert("wakeup.catch_up", "Catching up");
        en.insert("wakeup.birthday", "birthday");
        m.insert("en", en);

        // ── German ───────────────────────────────────────────────────────
        let mut de = HashMap::new();
        de.insert("approval.action", "Aktion: {tool}");
        de.insert("approval.with_file", "Datei");
        de.insert("approval.with_files", "Dateien");
        de.insert(
            "learning.rule_title",
            "Soll ich dir nichts mehr zu „{what}“ sagen?",
        );
        de.insert(
            "learning.rule_body_less",
            "Du hast {times}-mal „Weniger davon“ zu „{what}“ gesagt.",
        );
        de.insert("learning.rule_body_aside", "Ich habe dir {shown}-mal etwas zu „{what}“ gesagt, und {aside}-mal hast du es weggelegt, ohne es zu öffnen.");
        de.insert(
            "learning.rule_why",
            "Mir ist eine Gewohnheit aufgefallen, und ich frage lieber, als zu raten.",
        );
        de.insert("learning.rule_yes", "Ja, lass es");
        de.insert("learning.rule_digest", "Nur in Zusammenfassungen");
        de.insert("learning.rule_no", "Nein, sag es mir weiter");
        de.insert("learning.shown_stop", "Nichts zu „{what}“");
        de.insert(
            "learning.shown_digest",
            "„{what}“: nur in Zusammenfassungen",
        );
        de.insert("learning.shown_boost", "Mehr zu „{what}“");
        de.insert(
            "learning.activity_stop",
            "Gelernt: Ich sage dir nichts mehr zu „{what}“.",
        );
        de.insert(
            "learning.activity_digest",
            "Gelernt: Zu „{what}“ sage ich dir nur noch in Zusammenfassungen etwas.",
        );
        de.insert(
            "learning.activity_boost",
            "Gelernt: Was ich dir zu „{what}“ sage, greifst du meist auf – das bleibt so.",
        );
        de.insert("learning.week_title", "Wie war ich diese Woche?");
        de.insert(
            "learning.week_told",
            "Diese Woche habe ich dir {told} Dinge gesagt.",
        );
        de.insert(
            "learning.week_told_one",
            "Diese Woche habe ich dir eine Sache gesagt.",
        );
        de.insert("learning.week_opened", "{n} hast du geöffnet");
        de.insert("learning.week_acted", "bei {n} hast du etwas getan");
        de.insert("learning.week_put_aside", "{n} hast du weggelegt");
        de.insert("learning.week_not_looked_at", "{n} blieben ungesehen");
        de.insert(
            "learning.week_less",
            "{n}-mal hast du „Weniger davon“ gesagt.",
        );
        de.insert(
            "learning.week_ask",
            "Hat das so gepasst? Sag mir, was ich anders machen soll.",
        );
        de.insert(
            "learning.week_why",
            "Einmal pro Woche schaue ich zurück, damit du mich lenken kannst.",
        );
        de.insert("learning.week_reply", "Sag mir, was anders sein soll");
        de.insert(
            "health.why",
            "Ich sage es dir lieber, als still zu sein, ohne dass du weißt, warum.",
        );
        de.insert(
            "health.cannot_read.title",
            "„{name}“ kann ich gerade nicht lesen",
        );
        de.insert(
            "health.cannot_read.body",
            "Seit einigen Stunden komme ich da nicht mehr hinein. Was dort ankommt, bekomme ich deshalb vielleicht nicht mit. Schau unter Dein Selu → Worauf ich achte: Vielleicht muss es noch einmal eingerichtet werden.",
        );
        de.insert(
            "health.not_looked_at.title",
            "Bei „{name}“ bin ich im Rückstand",
        );
        de.insert(
            "health.not_looked_at.body",
            "Ich hätte dort schon vor Stunden nachsehen sollen und bin nicht dazu gekommen. Was dort ankommt, bekomme ich deshalb vielleicht nicht mit. Meist hilft es, Selu neu zu starten.",
        );
        de.insert(
            "health.cannot_judge.title",
            "Ich komme gerade nicht dazu, Neues durchzusehen",
        );
        de.insert(
            "health.cannot_judge.body",
            "{count} neue Dinge warten, weil ich den KI-Dienst, mit dem ich denke, nicht erreiche. Es geht nichts verloren: Sobald er wieder antwortet, sehe ich sie durch. Wenn das anhält, schau unter System nach dem KI-Dienst.",
        );
        de.insert(
            "health.stopped.title",
            "Ich schaue gerade nicht mehr nach Neuem",
        );
        de.insert(
            "health.stopped.body",
            "Bei mir hat sich etwas festgefahren, deshalb bekomme ich gerade nichts Neues mit. Meist hilft es, Selu neu zu starten.",
        );
        de.insert(
            "decisions.reason.told",
            "Ich habe dir Bescheid gegeben: {title}",
        );
        de.insert(
            "decisions.reason.in_summary",
            "Es war Teil einer Zusammenfassung: {title}",
        );
        de.insert(
            "decisions.reason.kept_card",
            "Ich habe es für deine nächste Zusammenfassung aufgehoben.",
        );
        de.insert(
            "decisions.reason.kept",
            "Es kann bis zu deiner nächsten Zusammenfassung warten.",
        );
        de.insert(
            "decisions.reason.not_told",
            "Ich dachte, das musst du nicht wissen.",
        );
        de.insert(
            "decisions.reason.looking",
            "Das sehe ich mir gerade noch an.",
        );
        de.insert(
            "decisions.reason.marked_low",
            "Dort, wo es herkam, war es als unwichtig markiert.",
        );
        de.insert(
            "decisions.reason.asked_never",
            "Du wolltest davon nichts hören.",
        );
        de.insert(
            "decisions.reason.asked_summary",
            "Du wolltest das nur in der Zusammenfassung hören.",
        );
        de.insert(
            "decisions.reason.not_judged",
            "Ich konnte es mir noch nicht richtig ansehen und habe es für deine nächste Zusammenfassung aufgehoben.",
        );
        de.insert(
            "decisions.reason.kept_private",
            "Das darf nur eine KI auf deinem eigenen Rechner lesen, und es gibt keine.",
        );
        de.insert(
            "decisions.lesson.more_of",
            "Sag mir Bescheid bei Dingen wie „{what}“.",
        );
        de.insert(
            "decisions.lesson.more",
            "Sag mir Bescheid bei Dingen wie diesem.",
        );
        de.insert(
            "decisions.lesson.less_of",
            "Dinge wie „{what}“ muss ich nicht wissen.",
        );
        de.insert(
            "decisions.lesson.less",
            "Dinge wie dieses muss ich nicht wissen.",
        );
        de.insert(
            "decisions.card.body",
            "{what}, von {from}. Ich hatte dir nichts davon gesagt.",
        );
        de.insert(
            "decisions.card.body_plain",
            "Ich hatte dir nichts davon gesagt.",
        );
        de.insert(
            "decisions.card.why",
            "Du hast gesagt, das hätte ich dir sagen sollen.",
        );
        de.insert("connection.card_title", "{skill} muss neu verbunden werden");
        de.insert(
            "connection.card_why",
            "Ich kann das erst wieder nutzen, wenn es neu verbunden ist. Bis dahin versuche ich es nicht weiter.",
        );
        de.insert("connection.card_action", "Neu verbinden");
        de.insert("connection.paused_title", "{skill} macht gerade Pause");
        de.insert(
            "connection.paused_body",
            "Du musst nichts tun. Sobald die Pause vorbei ist, mache ich von selbst weiter.",
        );
        de.insert(
            "connection.paused_why",
            "Ich kann das eine Weile nicht nutzen und versuche es bis dahin nicht weiter.",
        );
        de.insert(
            "connection.reason.logged_out",
            "Du wurdest dort abgemeldet.",
        );
        de.insert(
            "connection.reason.removed",
            "Die Verbindung zu deinem Selu wurde dort entfernt.",
        );
        de.insert("connection.reason.banned", "Das Konto wurde dort gesperrt.");
        de.insert(
            "connection.reason.temporarily_banned",
            "Das Konto ist dort vorübergehend gesperrt.",
        );
        de.insert("connection.reason.expired", "Die Anmeldung ist abgelaufen.");
        de.insert(
            "connection.reason.other",
            "Auf der anderen Seite hat sich etwas geändert.",
        );
        de.insert(
            "trust.recipient_title",
            "Soll ich das für {name} ab jetzt einfach machen?",
        );
        de.insert("trust.recipient_body", "Du hast {times}-mal Ja zu „{what}“ für {name} gesagt. Wenn du magst, mache ich das für {name} ab jetzt ohne Nachfrage und sage dir danach Bescheid – du kannst es immer zurücknehmen. Bei allen anderen frage ich weiter.");
        de.insert("approval.card_send", "Senden");
        de.insert("trust.offer_title", "Soll ich das ab jetzt einfach machen?");
        de.insert("trust.offer_body", "Du hast {times}-mal Ja zu „{what}“ gesagt. Wenn du magst, mache ich das ab jetzt ohne Nachfrage und sage dir danach Bescheid – du kannst es immer zurücknehmen.");
        de.insert(
            "trust.offer_why",
            "Du sagst dazu immer wieder Ja, darum frage ich einmal.",
        );
        de.insert("trust.offer_yes", "Ja, mach einfach");
        de.insert("trust.offer_no", "Nein, frag weiter");
        de.insert(
            "trust.activity_yes",
            "Gelernt: Das mache ich ab jetzt ohne Nachfrage.",
        );
        de.insert(
            "trust.activity_withdrawn",
            "Gelernt: Ich frage wieder, bevor ich das mache.",
        );
        de.insert(
            "rule.card_body",
            "Du wolltest, dass ich dir das sage: „{rule}“",
        );
        de.insert("rule.card_why", "Du wolltest davon erfahren.");
        de.insert("lock_screen.time_to_go", "Zeit zu gehen");
        de.insert("approval.card_title", "Darf ich das machen?");
        de.insert("approval.card_title_several", "Darf ich das alles machen?");
        de.insert(
            "approval.card_why",
            "Das ändert etwas, deshalb frage ich dich vorher.",
        );
        de.insert("approval.card_allow", "Erlauben");
        de.insert("approval.card_deny", "Jetzt nicht");
        de.insert("command.offer_title", "Tippe, um das zu erledigen");
        de.insert(
            "command.offer_title_unlock",
            "Entsperre dein Handy, um das zu erledigen",
        );
        de.insert(
            "conversation.cannot_be_deleted",
            "Dieser Chat ist immer für dich da und kann deshalb nicht gelöscht werden.",
        );
        de.insert("chat.tool.using", "Nutze {tool}...");
        de.insert("chat.tool.preparing", "Bereite {tool} vor...");
        de.insert("chat.thinking", "Denkt nach...");
        de.insert(
            "chat.still_working",
            "Arbeitet noch daran (Schritt {step})...",
        );
        de.insert("chat.wrapping_up", "Fasst zusammen, was bisher da ist...");
        de.insert(
            "chat.paused.not_done",
            "Ich bin schon eine Weile dran und noch nicht fertig, deshalb höre ich hier erst einmal auf. Was ich bisher gemacht habe, bleibt erhalten – sag „mach weiter“, und ich mache dort weiter.",
        );
        de.insert(
            "chat.paused.stuck",
            "Ich stoße immer wieder auf dasselbe Problem und komme nicht weiter, deshalb höre ich hier auf. Was ich bisher gemacht habe, bleibt erhalten. Sag mir, wie ich weitermachen soll – oder sag „mach weiter“, dann versuche ich es noch einmal.",
        );
        de.insert("artifact.generated_files", "Erstellte Dateien:");
        de.insert("chat.image_only_sent", "[Bild gesendet]");
        de.insert("chat.image_attached_note", "[Bild angehängt]");
        de.insert(
            "error.image_processing_unavailable",
            "Ich konnte das Bild gerade nicht verarbeiten. Versuch es bitte nochmal. Wenn es weiter nicht klappt, beschreib das Bild kurz und ich helfe dir direkt.",
        );
        de.insert(
            "image.model_not_configured",
            "Die Bilderstellung ist noch nicht aktiviert. Bitte den Admin, in den Einstellungen ein Bildmodell festzulegen.",
        );
        de.insert(
            "image.intent_ambiguous",
            "Möchtest du, dass ich das gesendete Bild bearbeite oder ein ganz neues erstelle?",
        );
        de.insert(
            "image.edit_requires_image",
            "Bitte sende zuerst ein Bild und sag mir dann, wie ich es bearbeiten soll.",
        );
        de.insert(
            "image.generated_ready",
            "Fertig. Ich habe ein Bild für dich erstellt.",
        );
        de.insert(
            "image.edited_ready",
            "Fertig. Ich habe dein Bild bearbeitet.",
        );

        // ── Commands ─────────────────────────────────────────────────
        de.insert("cmd.unknown", "Den Befehl `{cmd}` kenne ich nicht.");
        de.insert("cmd.help.title", "Das kannst du mit Befehlen machen:");
        de.insert(
            "cmd.help.footer",
            "Du kannst mich auch einfach in deinen eigenen Worten fragen.",
        );
        de.insert(
            "cmd.catalog.help.description",
            "Verf\u{00fc}gbare Befehle anzeigen",
        );

        // ── Remind commands ──────────────────────────────────────

        // ── Schedule list extras ─────────────────────────────────

        de.insert(
            "wakeup.first_look",
            "Ein erster Blick auf das, was dein Handy teilt",
        );
        de.insert("wakeup.coming_up", "Steht an: {title}");
        de.insert(
            "wakeup.coming_up_date",
            "Steht an: {name} – {label} am {date}",
        );
        de.insert("wakeup.due", "Fällig: {title}");
        de.insert("wakeup.day_start", "Start in den Tag");
        de.insert("wakeup.looking_around", "Ein Blick in die Runde");
        de.insert("wakeup.afternoon", "Überblick am Nachmittag");
        de.insert("wakeup.catch_up", "Kurzer Zwischenstand");
        de.insert("wakeup.birthday", "Geburtstag");
        m.insert("de", de);

        m
    });

/// Look up a translation key for the given language.
/// Falls back to English if the key is missing in the requested language.
/// Returns the key itself if not found in any language.
pub fn t<'a>(lang: &str, key: &'a str) -> &'a str {
    // Try the requested language first, then English
    if let Some(val) = TRANSLATIONS.get(lang).and_then(|m| m.get(key).copied()) {
        return val;
    }
    if let Some(val) = TRANSLATIONS.get("en").and_then(|m| m.get(key).copied()) {
        return val;
    }
    key
}

/// Look up a translation and replace `{tool}` with the provided tool name.
/// For templates that need simple variable substitution.
pub fn t_with_tool(lang: &str, key: &str, tool_name: &str) -> String {
    let template = t(lang, key);
    template.replace("{tool}", tool_name)
}

/// Look up a translation and fill its `{name}` places.
pub fn t_fill(lang: &str, key: &str, values: &[(&str, &str)]) -> String {
    let mut text = t(lang, key).to_string();
    for (name, value) in values {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

const MONTHS_EN: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MONTHS_DE: [&str; 12] = [
    "Jan.", "Feb.", "März", "Apr.", "Mai", "Juni", "Juli", "Aug.", "Sep.", "Okt.", "Nov.", "Dez.",
];

/// A day without its year, as people write it: "9 May" / "9. Mai".
pub fn day_and_month(date: chrono::NaiveDate, lang: &str) -> String {
    use chrono::Datelike;
    let month = date.month0() as usize;
    if lang.starts_with("de") {
        format!("{}. {}", date.day(), MONTHS_DE[month])
    } else {
        format!("{} {}", date.day(), MONTHS_EN[month])
    }
}

/// Look up a user's language preference from the database.
/// Falls back to "de" if not found.
pub async fn user_language(db: &sqlx::SqlitePool, user_id: &str) -> String {
    let result: Option<String> = sqlx::query_scalar("SELECT language FROM users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten();

    result.unwrap_or_else(|| "de".to_string())
}
