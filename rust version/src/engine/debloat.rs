//! Debloat (inside Super Optimizer): the catalogue of preinstalled apps, the Windows settings ("tweaks") that
//! add ads and clutter, their reversible changes, and what WatchTower removed. Real registry writes for the
//! tweaks with an exact backup for undo, real Appx removal / reinstall through PowerShell and winget, state in
//! `%APPDATA%\WatchTower\debloat\state-<user>.json`. Catalogue and tweak list generated from the original.

use super::{tr, util};
use crate::jobs::{Job, JobError};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[derive(Clone, Copy)]
struct Cat {
    m: &'static str,
    g: &'static str,
    n: &'static str,
    d: &'static str,
    store: &'static str,
    gone: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum V {
    N(i64),
    S(&'static str),
}

impl V {
    fn text(self) -> String {
        match self {
            V::N(n) => n.to_string(),
            V::S(s) => s.to_string(),
        }
    }
    fn json(self) -> Value {
        match self {
            V::N(n) => json!(n),
            V::S(s) => json!(s),
        }
    }
    fn same(self, cur: &str) -> bool {
        match self {
            V::N(n) => cur.trim().parse::<i64>().ok() == Some(n),
            V::S(s) => cur == s,
        }
    }
}

struct Vv {
    hive: &'static str,
    key: &'static str,
    name: &'static str,
    typ: &'static str,
    value: V,
    default: Option<V>,
}

struct Tweak {
    id: &'static str,
    g: &'static str,
    rec: bool,
    explorer: bool,
    when: &'static str,
    t: &'static str,
    d: &'static str,
    v: &'static [Vv],
}

const CATALOG: &[Cat] = &[
    Cat { m: "king.com.*", g: "safe", n: "King games (Candy Crush and others)", d: "Games Windows installs as a promotion.", store: "", gone: false },
    Cat { m: "Microsoft.BingNews", g: "safe", n: "Microsoft News", d: "News feed with ads. The same news is on the web.", store: "9WZDNCRFHVFW", gone: false },
    Cat { m: "Microsoft.BingWeather", g: "safe", n: "Weather", d: "MSN Weather. The forecast is also in Widgets and on the web.", store: "9WZDNCRFJ3Q2", gone: false },
    Cat { m: "Microsoft.BingSearch", g: "safe", n: "Bing Search", d: "Bing app that puts web results in Windows search.", store: "", gone: false },
    Cat { m: "Microsoft.BingFinance", g: "safe", n: "Money", d: "Old MSN Money app.", store: "", gone: true },
    Cat { m: "Microsoft.BingSports", g: "safe", n: "Sports", d: "Old MSN Sports app.", store: "", gone: true },
    Cat { m: "Microsoft.BingTranslator", g: "safe", n: "Translator", d: "Old Microsoft Translator app.", store: "", gone: false },
    Cat { m: "Microsoft.MicrosoftSolitaireCollection", g: "safe", n: "Solitaire Collection", d: "Card games with ads and a paid subscription.", store: "9WZDNCRFHWD2", gone: false },
    Cat { m: "Microsoft.GetHelp", g: "safe", n: "Get Help", d: "Opens Microsoft support articles. Settings already links to them.", store: "9PKDZBMV1H3T", gone: false },
    Cat { m: "Microsoft.Getstarted", g: "safe", n: "Tips", d: "Tips about Windows features.", store: "", gone: false },
    Cat { m: "Microsoft.WindowsFeedbackHub", g: "safe", n: "Feedback Hub", d: "Sends suggestions and bug reports to Microsoft.", store: "9NBLGGH4R32N", gone: false },
    Cat { m: "Microsoft.MicrosoftOfficeHub", g: "safe", n: "Microsoft 365 Copilot", d: "Launcher that advertises Microsoft 365. Word, Excel and the rest keep working without it.", store: "9WZDNCRD29V9", gone: false },
    Cat { m: "Clipchamp.Clipchamp", g: "safe", n: "Clipchamp", d: "Online video editor. Many of its features need an account.", store: "9P1J8S7CCWWT", gone: false },
    Cat { m: "MicrosoftTeams", g: "safe", n: "Teams (personal)", d: "The chat app from the first Windows 11 versions, already retired.", store: "", gone: true },
    Cat { m: "Microsoft.SkypeApp", g: "safe", n: "Skype", d: "Microsoft retired Skype in 2025.", store: "", gone: true },
    Cat { m: "Microsoft.People", g: "safe", n: "People", d: "Old contacts app.", store: "", gone: true },
    Cat { m: "Microsoft.Messaging", g: "safe", n: "Messaging", d: "Old messaging app.", store: "", gone: true },
    Cat { m: "Microsoft.OneConnect", g: "safe", n: "Mobile Plans", d: "Buys mobile data plans; almost no PC uses it.", store: "", gone: true },
    Cat { m: "Microsoft.Wallet", g: "safe", n: "Wallet", d: "Old payments app.", store: "", gone: true },
    Cat { m: "Microsoft.MixedReality.Portal", g: "safe", n: "Mixed Reality Portal", d: "Only for Windows Mixed Reality headsets, which Microsoft discontinued.", store: "", gone: true },
    Cat { m: "Microsoft.Microsoft3DViewer", g: "safe", n: "3D Viewer", d: "Viewer for 3D models.", store: "", gone: true },
    Cat { m: "Microsoft.Print3D", g: "safe", n: "Print 3D", d: "Old 3D printing app.", store: "", gone: true },
    Cat { m: "Microsoft.MSPaint", g: "safe", n: "Paint 3D", d: "Microsoft retired Paint 3D. The classic Paint is a different app.", store: "", gone: true },
    Cat { m: "Microsoft.549981C3F5F10", g: "safe", n: "Cortana", d: "Microsoft retired Cortana.", store: "", gone: true },
    Cat { m: "Microsoft.ZuneVideo", g: "safe", n: "Films & TV", d: "Old video player and store. Media Player plays videos too.", store: "9WZDNCRFJ3P2", gone: false },
    Cat { m: "Microsoft.WindowsMaps", g: "safe", n: "Maps", d: "Offline maps app that Microsoft is retiring.", store: "", gone: true },
    Cat { m: "Microsoft.PowerAutomateDesktop", g: "safe", n: "Power Automate", d: "Automation tool for businesses.", store: "9NFTCH6J7FHV", gone: false },
    Cat { m: "Microsoft.Windows.DevHome", g: "safe", n: "Dev Home", d: "Developer dashboard that Microsoft discontinued.", store: "", gone: true },
    Cat { m: "Microsoft.MicrosoftJournal", g: "safe", n: "Journal", d: "Handwritten notes for pens.", store: "", gone: false },
    Cat { m: "Microsoft.BingHealthAndFitness", g: "safe", n: "Health & Fitness", d: "Old MSN app.", store: "", gone: true },
    Cat { m: "Microsoft.BingTravel", g: "safe", n: "Travel", d: "Old MSN app.", store: "", gone: true },
    Cat { m: "Microsoft.BingFoodAndDrink", g: "safe", n: "Food & Drink", d: "Old MSN app.", store: "", gone: true },
    Cat { m: "Microsoft.Copilot", g: "choice", n: "Copilot", d: "Microsoft's AI assistant. Remove it if you don't use it.", store: "9NHT9RB2F4HD", gone: false },
    Cat { m: "MSTeams", g: "choice", n: "Microsoft Teams", d: "Chat and video calls. Keep it if you use it for work or school.", store: "XP8BT8DW290MPQ", gone: false },
    Cat { m: "Microsoft.OutlookForWindows", g: "choice", n: "Outlook (new)", d: "The new Outlook for email and calendar.", store: "9NRX63209R7B", gone: false },
    Cat { m: "microsoft.windowscommunicationsapps", g: "choice", n: "Mail and Calendar", d: "Old email app; Microsoft replaced it with the new Outlook.", store: "", gone: true },
    Cat { m: "Microsoft.Office.OneNote", g: "choice", n: "OneNote for Windows 10", d: "Old version of OneNote.", store: "9WZDNCRFHVJL", gone: false },
    Cat { m: "Microsoft.Todos", g: "choice", n: "Microsoft To Do", d: "Task lists synced with your Microsoft account.", store: "9NBLGGH5R558", gone: false },
    Cat { m: "Microsoft.MicrosoftStickyNotes", g: "choice", n: "Sticky Notes", d: "Notes on the desktop.", store: "9NBLGGH4QGHW", gone: false },
    Cat { m: "Microsoft.GamingApp", g: "choice", n: "Xbox", d: "Game Pass and the Xbox store. Keep it if you play PC Game Pass.", store: "9MV0B5HZVK9Z", gone: false },
    Cat { m: "Microsoft.XboxApp", g: "choice", n: "Xbox Console Companion", d: "Old Xbox app.", store: "", gone: true },
    Cat { m: "Microsoft.XboxGamingOverlay", g: "choice", n: "Game Bar", d: "Win+G: captures, performance and chat in games. Some games rely on it to record clips.", store: "9NZKPSTSNW4P", gone: false },
    Cat { m: "Microsoft.XboxSpeechToTextOverlay", g: "choice", n: "Xbox speech to text", d: "Accessibility in Xbox party chat.", store: "", gone: false },
    Cat { m: "Microsoft.YourPhone", g: "choice", n: "Phone Link", d: "Your phone's messages, calls and photos on the PC.", store: "9NMPJ99VJBWV", gone: false },
    Cat { m: "Microsoft.ZuneMusic", g: "choice", n: "Media Player", d: "The default Windows player for music and video. Without it, files open in another player you have.", store: "9WZDNCRFJ3PT", gone: false },
    Cat { m: "Microsoft.WindowsAlarms", g: "choice", n: "Clock", d: "Alarms, timers and Focus sessions.", store: "9WZDNCRFJ3PR", gone: false },
    Cat { m: "Microsoft.WindowsSoundRecorder", g: "choice", n: "Sound Recorder", d: "Records audio from the microphone.", store: "9WZDNCRFHWKN", gone: false },
    Cat { m: "Microsoft.WindowsCamera", g: "choice", n: "Camera", d: "Takes photos and videos with the webcam. Video call apps don't need it.", store: "9WZDNCRFJBBG", gone: false },
    Cat { m: "Microsoft.Windows.Photos", g: "choice", n: "Photos", d: "The default image viewer. Without it, images open in another viewer you have.", store: "9WZDNCRFJBH4", gone: false },
    Cat { m: "Microsoft.Paint", g: "choice", n: "Paint", d: "Simple image editor.", store: "9PCFS5B6T72H", gone: false },
    Cat { m: "Microsoft.ScreenSketch", g: "choice", n: "Snipping Tool", d: "Screenshots with Win+Shift+S and the Print Screen key.", store: "9MZ95KL8MR0L", gone: false },
    Cat { m: "Microsoft.WindowsCalculator", g: "choice", n: "Calculator", d: "Almost everyone uses it.", store: "9WZDNCRFHVN5", gone: false },
    Cat { m: "Microsoft.WindowsNotepad", g: "choice", n: "Notepad", d: "Plain text editor that many programs open.", store: "9MSMLRH6LZF3", gone: false },
    Cat { m: "MicrosoftCorporationII.QuickAssist", g: "choice", n: "Quick Assist", d: "Lets someone help you remotely. Scammers often ask people to open it.", store: "9P7BP5VNWKX5", gone: false },
    Cat { m: "MicrosoftWindows.CrossDevice", g: "choice", n: "Mobile devices", d: "Uses your phone as a webcam or shows its notifications on the PC.", store: "", gone: false },
    Cat { m: "SpotifyAB.SpotifyMusic", g: "choice", n: "Spotify", d: "Music. Often preinstalled as a promotion.", store: "9NCBCSZSJRSB", gone: false },
    Cat { m: "Disney.37853FC22B2CE", g: "choice", n: "Disney+", d: "Usually preinstalled as a promotion.", store: "9NXQXXLFST89", gone: false },
    Cat { m: "AmazonVideo.PrimeVideo", g: "choice", n: "Prime Video", d: "Usually preinstalled as a promotion.", store: "9P6RC76MSMMJ", gone: false },
    Cat { m: "4DF9E0F8.Netflix", g: "choice", n: "Netflix", d: "Usually preinstalled as a promotion.", store: "9WZDNCRFJ3TJ", gone: false },
    Cat { m: "BytedancePte.Ltd.TikTok", g: "choice", n: "TikTok", d: "Usually preinstalled as a promotion.", store: "", gone: false },
    Cat { m: "Facebook.Facebook", g: "choice", n: "Facebook", d: "Usually preinstalled as a promotion.", store: "", gone: false },
    Cat { m: "Facebook.InstagramBeta", g: "choice", n: "Instagram", d: "Usually preinstalled as a promotion.", store: "", gone: false },
    Cat { m: "7EE7776C.LinkedInforWindows", g: "choice", n: "LinkedIn", d: "Usually preinstalled as a promotion.", store: "9WZDNCRFJ4Q7", gone: false },
    Cat { m: "5319275A.WhatsAppDesktop", g: "choice", n: "WhatsApp", d: "Keep it if you use WhatsApp on the PC.", store: "9NKSQGP7F2NH", gone: false },
    Cat { m: "Microsoft.WindowsStore", g: "keep", n: "Microsoft Store", d: "Without it you can't install or update Store apps.", store: "", gone: false },
    Cat { m: "Microsoft.StorePurchaseApp", g: "keep", n: "Store purchases", d: "The Microsoft Store needs it to buy and download.", store: "", gone: false },
    Cat { m: "Microsoft.DesktopAppInstaller", g: "keep", n: "App Installer (winget)", d: "Installs and updates programs; WatchTower uses it too.", store: "", gone: false },
    Cat { m: "Microsoft.Winget.Source", g: "keep", n: "winget catalog", d: "The list of programs winget can install.", store: "", gone: false },
    Cat { m: "Microsoft.SecHealthUI", g: "keep", n: "Windows Security", d: "The antivirus and firewall settings.", store: "", gone: false },
    Cat { m: "Microsoft.WindowsTerminal", g: "keep", n: "Terminal", d: "The Windows 11 console: command prompts open in it.", store: "", gone: false },
    Cat { m: "Microsoft.XboxIdentityProvider", g: "keep", n: "Xbox Identity Provider", d: "Games use it to sign in to your Microsoft account.", store: "", gone: false },
    Cat { m: "Microsoft.Xbox.TCUI", g: "keep", n: "Xbox TCUI", d: "Sign-in and friends windows inside games.", store: "", gone: false },
    Cat { m: "MicrosoftWindows.Client.WebExperience", g: "keep", n: "Widgets board", d: "To hide Widgets, use the Widgets setting below instead.", store: "", gone: false },
    Cat { m: "Microsoft.WidgetsPlatformRuntime", g: "keep", n: "Widgets platform", d: "Other apps' widgets depend on it.", store: "", gone: false },
    Cat { m: "Microsoft.ApplicationCompatibilityEnhancements", g: "keep", n: "App compatibility", d: "Helps older apps and some codecs work.", store: "", gone: false },
    Cat { m: "Microsoft.MicrosoftEdge.Stable", g: "keep", n: "Microsoft Edge", d: "Windows and many apps open web content with it.", store: "", gone: false },
    Cat { m: "Microsoft.*Extension*", g: "keep", n: "Media extensions", d: "Codecs so Photos and other apps open HEIF, HEVC, WebP, AV1 and RAW files.", store: "", gone: false },
    Cat { m: "Microsoft.LanguageExperiencePack*", g: "keep", n: "Language pack", d: "The Windows display language.", store: "", gone: false },
];
const TWEAKS: &[Tweak] = &[
    Tweak { id: "start_recs", g: "ads", rec: true, explorer: false, when: "", t: "Suggestions and ads in Start", d: "Promoted apps and “recommendations” for tips, shortcuts and new apps in the Start menu.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "SystemPaneSuggestionsEnabled", typ: "dword", value: V::N(0), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "SubscribedContent-338388Enabled", typ: "dword", value: V::N(0), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", name: "Start_IrisRecommendations", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "auto_install", g: "ads", rec: true, explorer: false, when: "", t: "Apps Windows installs by itself", d: "Stops Windows from silently installing promoted apps and games such as Candy Crush.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "SilentInstalledAppsEnabled", typ: "dword", value: V::N(0), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "OemPreInstalledAppsEnabled", typ: "dword", value: V::N(0), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "PreInstalledAppsEnabled", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "lock_ads", g: "ads", rec: true, explorer: false, when: "", t: "Ads and fun facts on the lock screen", d: "The tips and promotions shown over the lock screen picture. The picture itself stays.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "RotatingLockScreenOverlayEnabled", typ: "dword", value: V::N(0), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "SubscribedContent-338387Enabled", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "settings_ads", g: "ads", rec: true, explorer: false, when: "", t: "Suggestions in Settings", d: "Suggested content and offers at the top of the Settings app.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "SubscribedContent-338393Enabled", typ: "dword", value: V::N(0), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "SubscribedContent-353694Enabled", typ: "dword", value: V::N(0), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "SubscribedContent-353696Enabled", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "tips", g: "ads", rec: true, explorer: false, when: "", t: "Tips and tricks notifications", d: "Notifications with tips and suggestions while you use Windows.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "SubscribedContent-338389Enabled", typ: "dword", value: V::N(0), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "SoftLandingEnabled", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "welcome", g: "ads", rec: true, explorer: false, when: "", t: "“Get even more out of Windows”", d: "The full-screen setup prompts after updates that push Microsoft 365, OneDrive and Game Pass.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\UserProfileEngagement", name: "ScoobeSystemSettingEnabled", typ: "dword", value: V::N(0), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager", name: "SubscribedContent-310093Enabled", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "account_ads", g: "ads", rec: true, explorer: false, when: "", t: "Account notifications in Start", d: "Badges on your picture in Start that suggest backing up or buying Microsoft 365.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", name: "Start_AccountNotifications", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "explorer_ads", g: "ads", rec: true, explorer: true, when: "", t: "Ads in File Explorer", d: "Notices from sync providers (such as OneDrive offers) at the top of File Explorer.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", name: "ShowSyncProviderNotifications", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "edge_shortcut", g: "ads", rec: true, explorer: false, when: "", t: "Edge shortcut on the desktop after updates", d: "Edge puts its shortcut back on the desktop every time it updates. This stops it.", v: &[Vv { hive: "HKLM", key: "SOFTWARE\\Policies\\Microsoft\\EdgeUpdate", name: "CreateDesktopShortcutDefault", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "web_search", g: "ai", rec: true, explorer: false, when: "", t: "Bing and web results in Start search", d: "Searching from Start only shows apps, files and settings on your PC.", v: &[Vv { hive: "HKCU", key: "Software\\Policies\\Microsoft\\Windows\\Explorer", name: "DisableSearchBoxSuggestions", typ: "dword", value: V::N(1), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Search", name: "BingSearchEnabled", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "search_highlights", g: "ai", rec: true, explorer: false, when: "", t: "Search highlights", d: "The daily illustrations and trending searches inside the search box.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\SearchSettings", name: "IsDynamicSearchBoxEnabled", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "widgets", g: "ai", rec: true, explorer: true, when: "", t: "Widgets", d: "Turns off the Widgets board with news and weather on the taskbar.", v: &[Vv { hive: "HKLM", key: "SOFTWARE\\Policies\\Microsoft\\Dsh", name: "AllowNewsAndInterests", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "copilot", g: "ai", rec: true, explorer: true, when: "", t: "Copilot in Windows", d: "Hides the Copilot button and turns off Copilot built into Windows. The Copilot app, if you have it, is in the apps list.", v: &[Vv { hive: "HKCU", key: "Software\\Policies\\Microsoft\\Windows\\WindowsCopilot", name: "TurnOffWindowsCopilot", typ: "dword", value: V::N(1), default: None }, Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", name: "ShowCopilotButton", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "recall", g: "ai", rec: true, explorer: false, when: "recall", t: "Recall", d: "Stops Windows from saving snapshots of your screen to search them later.", v: &[Vv { hive: "HKCU", key: "Software\\Policies\\Microsoft\\Windows\\WindowsAI", name: "DisableAIDataAnalysis", typ: "dword", value: V::N(1), default: None }] },
    Tweak { id: "tb_left", g: "taskbar", rec: false, explorer: true, when: "", t: "Align the taskbar to the left", d: "Start and the apps on the left, like in Windows 10.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", name: "TaskbarAl", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "tb_search", g: "taskbar", rec: false, explorer: true, when: "", t: "Hide the search box", d: "Start still searches when you type after opening it.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Search", name: "SearchboxTaskbarMode", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "tb_taskview", g: "taskbar", rec: false, explorer: true, when: "", t: "Hide Task view", d: "Win+Tab still opens it.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", name: "ShowTaskViewButton", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "tb_chat", g: "taskbar", rec: true, explorer: true, when: "chat", t: "Hide Chat", d: "The Teams chat button from the first Windows 11 versions.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", name: "TaskbarMn", typ: "dword", value: V::N(0), default: None }] },
    Tweak { id: "classic_menu", g: "explorer", rec: false, explorer: true, when: "", t: "Classic right-click menu", d: "The full right-click menu without “Show more options”.", v: &[Vv { hive: "HKCU", key: "Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\\InprocServer32", name: "", typ: "SZ", value: V::S(""), default: None }] },
    Tweak { id: "extensions", g: "explorer", rec: true, explorer: true, when: "", t: "Show file extensions", d: "Shows .exe, .pdf and the rest, so a “photo.jpg.exe” can't fool you.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", name: "HideFileExt", typ: "dword", value: V::N(0), default: Some(V::N(1)) }] },
    Tweak { id: "hidden", g: "explorer", rec: false, explorer: true, when: "", t: "Show hidden files", d: "Shows hidden files and folders such as AppData. System files stay hidden.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", name: "Hidden", typ: "dword", value: V::N(1), default: Some(V::N(2)) }] },
    Tweak { id: "this_pc", g: "explorer", rec: false, explorer: true, when: "", t: "Open File Explorer in This PC", d: "Opens on your drives instead of Home with recent files.", v: &[Vv { hive: "HKCU", key: "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", name: "LaunchTo", typ: "dword", value: V::N(1), default: None }] },
];

const GROUPS: &[(&str, &str)] = &[
    ("ads", "Ads and suggestions"),
    ("ai", "Search, Widgets and AI"),
    ("taskbar", "Taskbar"),
    ("explorer", "File Explorer"),
];

fn admin() -> bool {
    crate::win::is_admin()
}

fn need_admin() -> Value {
    json!({ "needAdmin": true })
}

fn hive(h: &str) -> util::RegHive {
    if h.eq_ignore_ascii_case("HKLM") {
        util::RegHive::Hklm
    } else {
        util::RegHive::Hkcu
    }
}

fn cat_match(pattern: &str, name: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        name.to_lowercase().starts_with(&prefix.to_lowercase())
    } else {
        pattern.eq_ignore_ascii_case(name)
    }
}

fn catalog_entry(name: &str) -> Option<&'static Cat> {
    CATALOG.iter().find(|c| cat_match(c.m, name))
}

fn build_number() -> u32 {
    util::reg_get_str(
        util::RegHive::Hklm,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "CurrentBuildNumber",
    )
    .and_then(|s| s.trim().parse::<u32>().ok())
    .unwrap_or(0)
}

fn present(tw: &Tweak) -> bool {
    match tw.when {
        "chat" => (22000..22631).contains(&build_number()),
        "recall" => {
            let win = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
            build_number() >= 26100
                && Path::new(&format!(
                    "{win}\\SystemApps\\MicrosoftWindows.Client.AIX_cw5n1h2txyewy"
                ))
                .is_dir()
        }
        _ => true,
    }
}

fn tid(tw: &Tweak) -> String {
    tr::t(tw.t)
}

fn did(tw: &Tweak) -> String {
    tr::t(tw.d)
}

// ======================================================================================= state
fn user_key() -> String {
    let u = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    u.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn state_path() -> std::path::PathBuf {
    util::data_path(&["debloat", &format!("state-{}.json", user_key())])
}

fn state() -> Value {
    let mut s = util::read_json(&state_path()).unwrap_or_else(|| json!({}));
    if !s.get("tweaks").map(Value::is_object).unwrap_or(false) {
        s["tweaks"] = json!({});
    }
    if !s.get("apps").map(Value::is_array).unwrap_or(false) {
        s["apps"] = json!([]);
    }
    s
}

fn save_state(s: &Value) -> bool {
    util::write_json(&state_path(), s)
}

fn restore_plan(rec: &Value, manifest_exists: bool) -> &'static str {
    if manifest_exists {
        "register"
    } else if rec.get("gone").and_then(Value::as_bool) == Some(true) {
        "none"
    } else if !util::sv(rec, "store").is_empty() {
        "store"
    } else if rec.get("wasProv").and_then(Value::as_bool) == Some(true)
        || rec.get("deprov").and_then(Value::as_bool) == Some(true)
    {
        "register"
    } else if !util::sv(rec, "family").is_empty() {
        "store"
    } else {
        "none"
    }
}

pub fn history() -> Value {
    let s = state();
    let mut out = Vec::new();
    for a in s["apps"].as_array().into_iter().flatten() {
        if a.get("reinstalled").and_then(Value::as_f64).unwrap_or(0.0) > 0.0 {
            continue;
        }
        let name = util::sv(a, "name");
        let label = util::sv(a, "label");
        let mf = util::sv(a, "manifest");
        let ex = !mf.is_empty() && Path::new(&mf).is_file();
        out.push(json!({
            "name": name,
            "label": if label.is_empty() { tr::t(&name) } else { tr::t(&label) },
            "t": a.get("t").cloned().unwrap_or(Value::Null),
            "family": a.get("family").cloned().unwrap_or(Value::Null),
            "deprov": a.get("deprov").and_then(Value::as_bool).unwrap_or(false),
            "restore": restore_plan(a, ex),
        }));
    }
    let mut tw: Vec<String> = s["tweaks"]
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    tw.sort();
    json!({ "tweaks": tw, "apps": out })
}

// ======================================================================================= tweaks
fn missing_keys(h: &str, key: &str) -> Vec<String> {
    let hk = hive(h);
    let parts: Vec<&str> = key.split('\\').filter(|p| !p.is_empty()).collect();
    let mut out = Vec::new();
    for i in (1..=parts.len()).rev() {
        let k = parts[..i].join("\\");
        if util::reg_key_exists(hk, &k) {
            break;
        }
        out.push(k);
    }
    out
}

fn tweak_needs_admin(tw: &Tweak) -> bool {
    tw.v.iter().any(|v| {
        v.hive.eq_ignore_ascii_case("HKLM")
            || v.key.to_lowercase().starts_with("software\\policies")
    })
}

fn tweak_state(tw: &Tweak) -> (&'static str, Vec<Value>) {
    let mut done = 0usize;
    let mut vals = Vec::new();
    for v in tw.v {
        let cur = util::reg_get(hive(v.hive), v.key, v.name);
        let is_off = cur.as_ref().map(|(_, d)| v.value.same(d)).unwrap_or(false);
        if is_off {
            done += 1;
        }
        vals.push(json!({
            "path": format!("{}\\{}", v.hive, v.key),
            "name": if v.name.is_empty() { "(Default)" } else { v.name },
            "now": cur.map(|(_, d)| json!(d)).unwrap_or(Value::Null),
            "to": v.value.json(),
        }));
    }
    let st = if done == tw.v.len() {
        "off"
    } else if done > 0 {
        "partial"
    } else {
        "on"
    };
    (st, vals)
}

fn tweak_backup(tw: &Tweak) -> Value {
    let mut prev = Vec::new();
    let mut created: Vec<Value> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for v in tw.v {
        let cur = util::reg_get(hive(v.hive), v.key, v.name);
        prev.push(json!({
            "hive": v.hive, "key": v.key, "name": v.name,
            "existed": cur.is_some(),
            "type": cur.as_ref().map(|(t, _)| json!(t)).unwrap_or(Value::Null),
            "data": cur.as_ref().map(|(_, d)| json!(d)).unwrap_or(Value::Null),
        }));
        for k in missing_keys(v.hive, v.key) {
            if seen.insert((v.hive.to_string(), k.to_lowercase())) {
                created.push(json!({ "hive": v.hive, "key": k }));
            }
        }
    }
    json!({ "id": tw.id, "t": util::now_s(), "prev": prev, "created": created })
}

fn apply_tweak(tw: &Tweak, save: &mut dyn FnMut(&Value) -> bool) -> Result<(), String> {
    let rec = tweak_backup(tw);
    let stored = save(&rec);
    let mut written: Vec<(util::RegHive, &str, &str)> = Vec::new();
    let mut ok = true;
    for v in tw.v {
        if util::reg_set_typed(hive(v.hive), v.key, v.name, v.typ, &v.value.text()) {
            written.push((hive(v.hive), v.key, v.name));
        } else {
            ok = false;
            break;
        }
    }
    if !ok {
        // put back what was written; the backup stays only if it was saved and something changed
        for (h, k, n) in written.iter().rev() {
            if let Some(p) = rec["prev"].as_array().and_then(|a| {
                a.iter().find(|p| {
                    util::sv(p, "key").eq_ignore_ascii_case(k)
                        && (util::sv(p, "name") == *n
                            || (util::sv(p, "name").is_empty() && n.is_empty()))
                })
            }) {
                if p.get("existed").and_then(Value::as_bool) == Some(true) {
                    let _ =
                        util::reg_set_typed(*h, k, n, &util::sv(p, "type"), &util::sv(p, "data"));
                } else {
                    let _ = util::reg_delete_value(*h, k, n);
                }
            }
        }
        return Err(if stored {
            "write failed".into()
        } else {
            "the backup couldn't be saved".into()
        });
    }
    if !stored {
        return Err("the backup couldn't be saved".into());
    }
    Ok(())
}

fn undo_tweak_rec(rec: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    if let Some(prev) = rec.get("prev").and_then(Value::as_array) {
        for p in prev.iter().rev() {
            let h = hive(&util::sv(p, "hive"));
            let k = util::sv(p, "key");
            let n = util::sv(p, "name");
            let ok = if p.get("existed").and_then(Value::as_bool) == Some(true) {
                util::reg_set_typed(h, &k, &n, &util::sv(p, "type"), &util::sv(p, "data"))
            } else if n.is_empty() {
                true
            } else {
                let _ = util::reg_delete_value(h, &k, &n);
                true
            };
            if !ok {
                errors.push(format!("{}\\{}\\{}", util::sv(p, "hive"), k, n));
            }
        }
    }
    let mut created: Vec<(String, String)> = rec
        .get("created")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| (util::sv(c, "hive"), util::sv(c, "key")))
        .collect();
    created.sort_by_key(|c| std::cmp::Reverse(c.1.matches('\\').count()));
    for (h, k) in created {
        let hk = hive(&h);
        if let Ok(key) = winreg::RegKey::predef(hk.root()).open_subkey(&k) {
            if key.enum_keys().next().is_none() && key.enum_values().next().is_none() {
                let _ = winreg::RegKey::predef(hk.root()).delete_subkey(&k);
            }
        }
    }
    errors
}

fn default_tweak(tw: &Tweak) -> Vec<String> {
    let mut errors = Vec::new();
    for v in tw.v {
        let ok = match v.default {
            None => {
                if v.name.is_empty() {
                    true
                } else {
                    let _ = util::reg_delete_value(hive(v.hive), v.key, v.name);
                    true
                }
            }
            Some(d) => util::reg_set_typed(hive(v.hive), v.key, v.name, v.typ, &d.text()),
        };
        if !ok {
            errors.push(format!("{}\\{}\\{}", v.hive, v.key, v.name));
        }
    }
    errors
}

fn broadcast() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };
    for what in ["TraySettings", "Policy", "ImmersiveColorSet"] {
        let w = crate::win::wide(what);
        let mut res: usize = 0;
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                w.as_ptr() as isize,
                SMTO_ABORTIFHUNG,
                500,
                &mut res,
            );
        }
    }
}

fn tweak_by_id(id: &str) -> Option<&'static Tweak> {
    TWEAKS.iter().find(|t| t.id == id)
}

pub fn tweaks_list() -> Value {
    let st = state();
    let ours = st["tweaks"].as_object().cloned().unwrap_or_default();
    let mut items = Vec::new();
    for tw in TWEAKS {
        if !present(tw) {
            continue;
        }
        let (state, vals) = tweak_state(tw);
        items.push(json!({
            "id": tw.id, "g": tw.g, "t": tid(tw), "d": did(tw), "rec": tw.rec, "explorer": tw.explorer,
            "admin": tweak_needs_admin(tw), "state": state, "ours": ours.contains_key(tw.id), "vals": vals,
        }));
    }
    let groups: Vec<Value> = GROUPS
        .iter()
        .map(|(id, n)| json!({ "id": id, "n": tr::t(n) }))
        .collect();
    json!({ "items": items, "groups": groups, "admin": admin() })
}

/// Undo of one tweak: the backup if WatchTower made the change, otherwise the Windows default.
pub fn tweak_undo(id: &str) -> Result<Value, String> {
    let Some(tw) = tweak_by_id(id) else {
        return Err(id.to_string());
    };
    if tweak_needs_admin(tw) && !admin() {
        return Ok(need_admin());
    }
    let mut st = state();
    let rec = st["tweaks"].as_object_mut().and_then(|o| o.remove(id));
    let errors = match &rec {
        Some(r) => undo_tweak_rec(r),
        None => default_tweak(tw),
    };
    if let Some(r) = rec {
        if !errors.is_empty() {
            st["tweaks"][id] = r;
        }
    }
    if !save_state(&st) {
        // The change is done; only the record couldn't be updated. Say so in the errors.
        return Ok(
            json!({ "ok": false, "errors": ["record not updated"], "explorer": tw.explorer }),
        );
    }
    broadcast();
    Ok(json!({ "ok": errors.is_empty(), "errors": errors, "explorer": tw.explorer }))
}

pub fn open_store(family: &str) -> Result<Value, String> {
    let valid = family
        .split_once('_')
        .map(|(a, b)| {
            !a.is_empty()
                && a.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
                && b.len() == 13
                && b.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
        .unwrap_or(false);
    if !valid {
        return Err(family.to_string());
    }
    let url = format!("ms-windows-store://pdp/?PFN={family}");
    let _ = util::run_exe("cmd.exe", &["/C", "start", "", &url], 10);
    Ok(json!(true))
}

// ======================================================================================= apps
fn ps_quote_dq(s: &str) -> String {
    s.replace('`', "``").replace('"', "`\"").replace('$', "`$")
}

fn installed() -> Vec<Value> {
    let script = "Get-AppxPackage | Where-Object { -not $_.IsFramework -and -not $_.IsResourcePackage -and -not $_.NonRemovable } | Select-Object Name, PackageFullName, PackageFamilyName, InstallLocation, @{n='Version';e={[string]$_.Version}} | ConvertTo-Json -Compress";
    util::run_ps(script, 60)
        .map(|v| {
            util::to_array(v)
                .into_iter()
                .filter(|r| !util::sv(r, "Name").is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn provisioned() -> Option<HashSet<String>> {
    if !admin() {
        return None;
    }
    let v = util::run_ps(
        "Get-AppxProvisionedPackage -Online | Select-Object DisplayName | ConvertTo-Json -Compress",
        60,
    )?;
    Some(
        util::to_array(v)
            .into_iter()
            .map(|r| util::sv(&r, "DisplayName"))
            .filter(|s| !s.is_empty())
            .collect(),
    )
}

fn folder_size(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    let mut n = 0;
    while let Some(p) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&p) else {
            continue;
        };
        for e in rd.flatten() {
            n += 1;
            if n > 200_000 {
                return total;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                stack.push(e.path());
            } else if let Ok(m) = e.metadata() {
                total += m.len();
            }
        }
    }
    total
}

fn sizes_path() -> std::path::PathBuf {
    util::data_path(&["debloat", "sizes.json"])
}

fn make_item(r: &Value, prov: Option<&HashSet<String>>) -> Option<Value> {
    let name = util::sv(r, "Name");
    let c = catalog_entry(&name)?;
    Some(json!({
        "id": util::sv(r, "PackageFullName"),
        "name": name,
        "family": util::sv(r, "PackageFamilyName"),
        "label": tr::t(c.n),
        "desc": tr::t(c.d),
        "g": c.g,
        "loc": util::sv(r, "InstallLocation"),
        "version": util::sv(r, "Version"),
        "store": c.store,
        "gone": c.gone,
        "prov": prov.map(|p| p.contains(&util::sv(r, "Name"))),
        "size": Value::Null,
        "icon": Value::Null,
        "restore": if c.gone { "none" } else { "store" },
    }))
}

/// `debloat.apps_scan`: the catalogued apps that are installed, with sizes; changes nothing.
pub fn apps_scan(job: &mut Job) -> Result<Value, JobError> {
    job.progress(
        Some(0.05),
        Some(&tr::t("Reading the installed apps…")),
        Value::Null,
        false,
    );
    let inst = installed();
    let prov = provisioned();
    let items: Vec<Value> = inst
        .iter()
        .filter_map(|r| make_item(r, prov.as_ref()))
        .collect();
    // keep the newest version of each named app
    let mut seen: HashMap<String, Value> = HashMap::new();
    for it in items {
        let k = util::sv(&it, "name").to_lowercase();
        let newer = seen
            .get(&k)
            .map(|old| util::sv(&it, "version") > util::sv(old, "version"))
            .unwrap_or(true);
        if newer {
            seen.insert(k, it);
        }
    }
    let mut items: Vec<Value> = seen.into_values().collect();
    let rank = |g: &str| match g {
        "safe" => 0,
        "choice" => 1,
        _ => 2,
    };
    items.sort_by(|a, b| {
        rank(&util::sv(a, "g"))
            .cmp(&rank(&util::sv(b, "g")))
            .then_with(|| {
                util::sv(a, "label")
                    .to_lowercase()
                    .cmp(&util::sv(b, "label").to_lowercase())
            })
    });
    job.progress(
        Some(0.35),
        Some(&tr::t("Reading the installed apps...")),
        json!({ "items": items.clone() }),
        true,
    );
    let mut sizes: Map<String, Value> = util::read_json(&sizes_path())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let n = items.len().max(1);
    for i in 0..items.len() {
        let _ = job.check();
        let loc = util::sv(&items[i], "loc");
        if !loc.is_empty() {
            let id = util::sv(&items[i], "id");
            if let Some(s) = sizes.get(&id).and_then(Value::as_u64) {
                items[i]["size"] = json!(s);
            } else if Path::new(&loc).is_dir() {
                let s = folder_size(Path::new(&loc));
                items[i]["size"] = json!(s);
                sizes.insert(id, json!(s));
            }
        }
        job.progress(
            Some(0.35 + 0.6 * (i + 1) as f64 / n as f64),
            Some(&tr::t("Measuring the apps...")),
            json!(items.clone()),
            true,
        );
    }
    let _ = util::write_json(&sizes_path(), &Value::Object(sizes));
    // "keep" entries that are several packages (media extensions, language packs) are shown as one row
    let mut merged: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Value> = Vec::new();
    for it in items {
        if util::sv(&it, "g") != "keep" {
            out.push(it);
            continue;
        }
        let label = util::sv(&it, "label");
        if let Some(&idx) = merged.get(&label) {
            let m = &mut out[idx];
            m["count"] = json!(m["count"].as_u64().unwrap_or(1) + 1);
            m["size"] = json!(m["size"].as_u64().unwrap_or(0) + it["size"].as_u64().unwrap_or(0));
        } else {
            let mut v = it;
            v["count"] = json!(1);
            merged.insert(label, out.len());
            out.push(v);
        }
    }
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    Ok(json!({
        "items": out,
        "admin": admin(),
        "provKnown": prov.is_some(),
        "removed": history()["apps"],
    }))
}

fn valid_full_name(full: &str) -> bool {
    !full.is_empty()
        && full.len() < 260
        && full
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-~".contains(c))
}

fn ps_ok(script: &str, marker: &str, timeout: u64) -> (bool, String) {
    match util::run_ps_text(script, timeout) {
        Some(out) => (out.lines().any(|l| l.trim() == marker), out),
        None => (false, String::new()),
    }
}

fn store_id_valid(s: &str) -> bool {
    (12..=14).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

/// `debloat.apply(plan)`: plan `{apps:[package full names], deprov, tweaks:[ids]}`.
pub fn apply(job: &mut Job, plan: &Value) -> Result<Value, JobError> {
    let admin = admin();
    let apps: Vec<String> = plan
        .get("apps")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let tids: Vec<String> = plan
        .get("tweaks")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let deprov = plan.get("deprov").and_then(Value::as_bool).unwrap_or(false) && admin;
    let mut removed: Vec<Value> = Vec::new();
    let mut failed: Vec<Value> = Vec::new();
    let mut tw_done: Vec<String> = Vec::new();
    let mut tw_failed: Vec<Value> = Vec::new();
    let mut skipped_admin: Vec<String> = Vec::new();
    let mut explorer = false;
    let total = (apps.len() + tids.len()).max(1);
    let mut n = 0usize;
    let inst: HashMap<String, Value> = if apps.is_empty() {
        HashMap::new()
    } else {
        job.progress(
            Some(0.0),
            Some(&tr::t("Reading the installed apps…")),
            Value::Null,
            true,
        );
        installed()
            .into_iter()
            .map(|r| (util::sv(&r, "PackageFullName"), r))
            .collect()
    };
    for full in &apps {
        let _ = job.check();
        n += 1;
        let Some(r) = inst.get(full) else {
            failed.push(json!({ "id": full, "error": tr::t("It's no longer installed.") }));
            continue;
        };
        let name = util::sv(r, "Name");
        let Some(c) = catalog_entry(&name) else {
            failed
                .push(json!({ "id": full, "error": tr::t("WatchTower doesn't remove this app.") }));
            continue;
        };
        if c.g == "keep" {
            failed
                .push(json!({ "id": full, "error": tr::t("WatchTower doesn't remove this app.") }));
            continue;
        }
        let label = tr::t(c.n);
        job.progress(
            Some((n - 1) as f64 / total as f64),
            Some(&tr::tf("Removing {name}…", &[("name", label.clone())])),
            Value::Null,
            false,
        );
        if !valid_full_name(full) {
            failed
                .push(json!({ "id": full, "error": tr::t("WatchTower doesn't remove this app.") }));
            continue;
        }
        let loc = util::sv(r, "InstallLocation");
        let manifest = if loc.is_empty() {
            String::new()
        } else {
            format!("{loc}\\AppxManifest.xml")
        };
        let rec = json!({
            "id": full, "name": name, "family": util::sv(r, "PackageFamilyName"), "label": c.n,
            "version": util::sv(r, "Version"), "store": c.store, "gone": c.gone, "loc": loc,
            "manifest": manifest, "wasProv": Value::Null, "deprov": deprov, "t": util::now_s(),
        });
        // save the restore record BEFORE removing it; without the record nothing is removed
        let blocked = {
            let mut st = state();
            let mut list: Vec<Value> = st["apps"].as_array().cloned().unwrap_or_default();
            list.retain(|a| util::sv(a, "name") != name);
            list.push(rec.clone());
            st["apps"] = Value::Array(list);
            !save_state(&st)
        };
        if blocked {
            let msg = tr::t("Not removed: its restore record couldn't be saved.");
            failed.push(json!({ "id": full, "error": msg }));
            continue;
        }
        let mut script = format!(
            "Remove-AppxPackage -Package '{}' -ErrorAction Stop; 'removed'",
            util::psq(full)
        );
        if deprov && c.g != "keep" {
            script.push_str(&format!(
                "; Get-AppxProvisionedPackage -Online | Where-Object DisplayName -eq '{}' | Remove-AppxProvisionedPackage -Online -ErrorAction Stop | Out-Null; 'deprovisioned'",
                util::psq(&name)
            ));
        }
        let (ok, out) = ps_ok(&script, "removed", 180);
        if !ok {
            let mut st = state();
            if let Some(list) = st["apps"].as_array_mut() {
                list.retain(|a| util::sv(a, "name") != name);
            }
            let _ = save_state(&st);
            let last = out.lines().last().unwrap_or("").to_string();
            failed.push(json!({
                "id": full,
                "error": if last.is_empty() { tr::t("Windows didn't remove it.") } else { last },
            }));
            continue;
        }
        let mf_exists = !manifest.is_empty() && Path::new(&manifest).is_file();
        let plan_restore = restore_plan(&rec, mf_exists);
        removed.push(json!({ "id": full, "name": name, "label": label, "restore": plan_restore }));
    }
    for id in &tids {
        let _ = job.check();
        n += 1;
        let Some(tw) = tweak_by_id(id) else { continue };
        if tweak_needs_admin(tw) && !admin {
            skipped_admin.push(id.clone());
            continue;
        }
        let label = tid(tw);
        job.progress(
            Some((n - 1) as f64 / total as f64),
            Some(&label),
            Value::Null,
            false,
        );
        // The state closure writes the backup under the tweak id, keeping the oldest backup.
        let mut added = false;
        let mut save_failed = false;
        let res = {
            let mut save = |rec: &Value| -> bool {
                let mut st = state();
                let had = st["tweaks"]
                    .as_object()
                    .map(|o| o.contains_key(tw.id))
                    .unwrap_or(false);
                if !had {
                    st["tweaks"][tw.id] = rec.clone();
                    added = true;
                }
                if save_state(&st) {
                    true
                } else {
                    save_failed = true;
                    false
                }
            };
            apply_tweak(tw, &mut save)
        };
        if let Err(e) = res {
            if added && !save_failed {
                let mut st = state();
                if let Some(o) = st["tweaks"].as_object_mut() {
                    o.remove(tw.id);
                }
                let _ = save_state(&st);
            }
            tw_failed.push(json!({ "id": id, "error": if save_failed { tr::t("Not changed: its backup couldn't be saved.") } else { e } }));
            continue;
        }
        tw_done.push(id.clone());
        explorer = explorer || tw.explorer;
    }
    if !tw_done.is_empty() {
        broadcast();
    }
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    Ok(json!({
        "removed": removed, "failed": failed, "tweaks": tw_done, "tweakFailed": tw_failed,
        "skippedAdmin": skipped_admin, "explorer": explorer,
    }))
}

fn remark_reinstalled(name: &str) -> Result<(), JobError> {
    let mut st = state();
    let mut hit = false;
    if let Some(list) = st["apps"].as_array_mut() {
        for a in list.iter_mut() {
            if util::sv(a, "name") == name {
                a["reinstalled"] = json!(util::now_s());
                hit = true;
            }
        }
    }
    if hit && !save_state(&st) {
        return Err(JobError::Failed("could not save the state".into()));
    }
    Ok(())
}

/// `debloat.reinstall(name)`: registers its files if still on disk, otherwise installs from the Store (winget),
/// otherwise opens its Store page.
pub fn reinstall(job: &mut Job, name: &str) -> Result<Value, JobError> {
    let st = state();
    let rec = st["apps"]
        .as_array()
        .and_then(|a| {
            a.iter().find(|x| {
                util::sv(x, "name") == name
                    && x.get("reinstalled").and_then(Value::as_f64).unwrap_or(0.0) <= 0.0
            })
        })
        .cloned();
    let Some(rec) = rec else {
        return Err(JobError::Failed(name.to_string()));
    };
    let raw_label = util::sv(&rec, "label");
    let label = if raw_label.is_empty() {
        tr::t(name)
    } else {
        tr::t(&raw_label)
    };
    let manifest = util::sv(&rec, "manifest");
    let mf_exists = !manifest.is_empty() && Path::new(&manifest).is_file();
    let mut how: &str = restore_plan(&rec, mf_exists);
    job.progress(
        Some(0.05),
        Some(&tr::tf("Reinstalling {name}…", &[("name", label.clone())])),
        Value::Null,
        true,
    );
    let mut ok = false;
    let mut way = how.to_string();
    let mut out = String::new();
    if how == "register" {
        let valid = manifest.len() > 5
            && manifest.to_lowercase().ends_with("\\appxmanifest.xml")
            && manifest.as_bytes().get(1) == Some(&b':')
            && manifest.as_bytes().get(2) == Some(&b'\\')
            && !manifest.contains('\'')
            && !manifest.contains('"');
        if valid {
            let script = format!(
                "Add-AppxPackage -Register '{}' -DisableDevelopmentMode -ErrorAction Stop; 'ok'",
                manifest
            );
            let (o, text) = ps_ok(&script, "ok", 180);
            ok = o;
            out = text;
        }
        if !ok {
            how = if rec.get("gone").and_then(Value::as_bool) == Some(true) {
                "none"
            } else {
                "store"
            };
        }
    }
    if !ok && how == "store" {
        let store = util::sv(&rec, "store");
        if !store.is_empty() && store_id_valid(&store) {
            way = "winget".into();
            if let Some((o, text, _)) = util::run_exe(
                "winget.exe",
                &[
                    "install",
                    "--id",
                    &store,
                    "--source",
                    "msstore",
                    "--accept-package-agreements",
                    "--accept-source-agreements",
                    "--silent",
                    "--disable-interactivity",
                ],
                600,
            ) {
                ok = o;
                out = text;
            }
        }
    }
    if !ok && how == "store" {
        let family = util::sv(&rec, "family");
        if !family.is_empty() && open_store(&family).is_ok() {
            job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
            return Ok(json!({ "ok": false, "store": true, "label": label }));
        }
    }
    if ok {
        remark_reinstalled(name)?;
    }
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    let tail: String = out
        .chars()
        .rev()
        .take(300)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    Ok(json!({ "ok": ok, "way": way, "gone": how == "none", "label": label, "msg": tail }))
}

/// `debloat.undo_all`: undoes every tweak WatchTower applied and reinstalls the apps it removed where possible.
pub fn undo_all(job: &mut Job) -> Result<Value, JobError> {
    let admin = admin();
    let st = state();
    let mut tids: Vec<String> = st["tweaks"]
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    tids.sort();
    let apps: Vec<Value> = st["apps"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.get("reinstalled").and_then(Value::as_f64).unwrap_or(0.0) <= 0.0)
        .collect();
    let total = (tids.len() + apps.len()).max(1);
    let mut res_tw: Vec<String> = Vec::new();
    let mut res_tw_failed: Vec<String> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut apps_ok: Vec<String> = Vec::new();
    let mut apps_store: Vec<Value> = Vec::new();
    let mut apps_gone: Vec<String> = Vec::new();
    let mut apps_failed: Vec<String> = Vec::new();
    let mut n = 0usize;
    for id in &tids {
        n += 1;
        let tw = tweak_by_id(id);
        if let Some(tw) = tw {
            if tweak_needs_admin(tw) && !admin {
                skipped.push(id.clone());
                continue;
            }
        }
        job.progress(
            Some(n as f64 / total as f64),
            Some(&tw.map(tid).unwrap_or_else(|| id.clone())),
            Value::Null,
            false,
        );
        let mut s = state();
        let rec = s["tweaks"].as_object_mut().and_then(|o| o.remove(id));
        let errs = match &rec {
            Some(r) => undo_tweak_rec(r),
            None => Vec::new(),
        };
        if let Some(r) = rec {
            if !errs.is_empty() {
                s["tweaks"][id] = r;
            }
        }
        let _ = save_state(&s);
        if errs.is_empty() {
            res_tw.push(id.clone());
        } else {
            res_tw_failed.push(id.clone());
        }
    }
    for a in &apps {
        n += 1;
        let _ = job.check();
        let name = util::sv(a, "name");
        let raw_label = util::sv(a, "label");
        let label = if raw_label.is_empty() {
            tr::t(&name)
        } else {
            tr::t(&raw_label)
        };
        let manifest = util::sv(a, "manifest");
        let mf_exists = !manifest.is_empty() && Path::new(&manifest).is_file();
        let how = restore_plan(a, mf_exists);
        job.progress(
            Some(n as f64 / total as f64),
            Some(&tr::tf("Reinstalling {name}…", &[("name", label.clone())])),
            Value::Null,
            false,
        );
        if how == "none" {
            apps_gone.push(label);
            continue;
        }
        if how == "store" && util::sv(a, "store").is_empty() {
            apps_store.push(json!({ "label": label, "family": util::sv(a, "family") }));
            continue;
        }
        let r = reinstall(job, &name)?;
        if r["ok"].as_bool() == Some(true) {
            apps_ok.push(label);
        } else if r["store"].as_bool() == Some(true) {
            apps_store.push(json!({ "label": label, "family": util::sv(a, "family") }));
        } else {
            apps_failed.push(label);
        }
    }
    if !tids.is_empty() {
        broadcast();
    }
    job.progress(Some(1.0), Some(&tr::t("Done")), Value::Null, true);
    Ok(json!({
        "tweaks": res_tw, "tweakFailed": res_tw_failed, "skippedAdmin": skipped, "apps": apps_ok,
        "appsStore": apps_store, "appsGone": apps_gone, "appsFailed": apps_failed,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_matches_patterns() {
        assert_eq!(
            catalog_entry("king.com.CandyCrushSaga").map(|c| c.g),
            Some("safe")
        );
        assert_eq!(
            catalog_entry("microsoft.bingnews").map(|c| c.n),
            Some("Microsoft News")
        );
        assert_eq!(
            catalog_entry("Microsoft.WindowsStore").map(|c| c.g),
            Some("keep")
        );
        assert!(catalog_entry("Definitely.Not.Catalogued").is_none());
    }

    #[test]
    fn tweaks_are_well_formed() {
        assert!(TWEAKS.len() >= 20);
        let ids: HashSet<&str> = TWEAKS.iter().map(|t| t.id).collect();
        assert_eq!(ids.len(), TWEAKS.len());
        for t in TWEAKS {
            assert!(!t.v.is_empty(), "{} has no values", t.id);
            for v in t.v {
                assert!(v.hive == "HKCU" || v.hive == "HKLM");
                assert!(v.typ.eq_ignore_ascii_case("dword") || v.typ.eq_ignore_ascii_case("sz"));
            }
        }
    }

    #[test]
    fn admin_rules_match_reference() {
        let explorer = tweak_by_id("extensions").unwrap();
        assert!(!tweak_needs_admin(explorer));
        let widgets = tweak_by_id("widgets").unwrap();
        assert!(tweak_needs_admin(widgets));
        let web = tweak_by_id("web_search").unwrap();
        assert!(tweak_needs_admin(web));
    }

    #[test]
    fn store_id_and_family_validation() {
        assert!(store_id_valid("9WZDNCRFHVFW"));
        assert!(!store_id_valid("bad id"));
        assert!(open_store("bad family").is_err());
    }

    #[test]
    fn default_restore_plan_rules() {
        assert_eq!(restore_plan(&json!({}), true), "register");
        assert_eq!(
            restore_plan(&json!({"gone": true, "store": "9X"}), false),
            "none"
        );
        assert_eq!(restore_plan(&json!({"store": "9X"}), false), "store");
        assert_eq!(restore_plan(&json!({"family": "A.B_c"}), false), "store");
        assert_eq!(restore_plan(&json!({}), false), "none");
    }
}
