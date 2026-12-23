//! The site extractors and the order they are tried in. A link no site claims goes to `generic`, which also hands
//! players embedded in other pages to the extractors here.
//!
//! Every site module has the same two functions: `matches(url) -> bool` and
//! `async extract(http, url) -> Result<Extracted>`.

pub mod batches;
pub mod acfun;
pub mod apivideo;
pub mod applepodcasts;
pub mod archive_org;
pub mod ard;
pub mod arte;
pub mod audioboom;
pub mod audius;
pub mod bandcamp;
pub mod bbc;
pub mod bigthink;
pub mod bilibili;
pub mod bilibili_intl;
pub mod bilibili_live;
pub mod bitchute;
pub mod bluesky;
pub mod boxcom;
pub mod brightcove;
pub mod bunnycdn;
pub mod buzzsprout;
pub mod capcut;
pub mod castbox;
pub mod catbox;
pub mod cbc;
pub mod cloudflarestream;
pub mod cnn;
pub mod coub;
pub mod cspan;
pub mod dacast;
pub mod dailymotion;
pub mod dropbox;
pub mod drtv;
pub mod dzen;
pub mod facebook;
pub mod feed;
pub mod filehost;
pub mod flickr;
pub mod francetv;
pub mod freesound;
pub mod generic;
pub mod giphy;
pub mod googledrive;
pub mod googlephotos;
pub mod hearthis;
pub mod huya;
pub mod icloud;
pub mod ifunny;
pub mod iheart;
pub mod imgflip;
pub mod imgur;
pub mod instagram;
pub mod jamendo;
pub mod jwplayer;
pub mod kaltura;
pub mod kick;
pub mod libsyn;
pub mod linkedin;
pub mod loom;
pub mod mastodon;
pub mod medaltv;
pub mod mega;
pub mod mediafire;
pub mod mixcloud;
pub mod mux;
pub mod nasa;
pub mod naver;
pub mod nebula;
pub mod nhk;
pub mod niconico;
pub mod ninegag;
pub mod nrk;
pub mod odysee;
pub mod okru;
pub mod onedrive;
pub mod panopto;
pub mod patreon;
pub mod pbs;
pub mod peertube;
pub mod picarto;
pub mod pinterest;
pub mod pixeldrain;
pub mod pocketcasts;
pub mod rai;
pub mod reddit;
pub mod redgifs;
pub mod rtve;
pub mod rutube;
pub mod snapchat;
pub mod soop;
pub mod soundcloud;
pub mod spotify;
pub mod spotlightr;
pub mod spreaker;
pub mod sproutvideo;
pub mod steam;
pub mod streamable;
pub mod substack;
pub mod svt;
pub mod ted;
pub mod telegram;
pub mod tenor;
pub mod threads;
pub mod tiktok;
pub mod tumblr;
pub mod tunein;
pub mod twitch;
pub mod twitter;
pub mod uplynk;
pub mod ustream;
pub mod vhx;
pub mod videopress;
pub mod vidio;
pub mod vidyard;
pub mod viloud;
pub mod vimeo;
pub mod vk;
pub mod wetransfer;
pub mod wistia;
pub mod yle;
pub mod youtube;
pub mod yuja;
pub mod zdf;

// News.
pub mod abcnews;
pub mod aljazeera;
pub mod amp;
pub mod anvato;
pub mod bloomberg;
pub mod cbsnews;
pub mod cnbc;
pub mod dailymail;
pub mod dw;
pub mod foxnews;
pub mod independent;
pub mod nbcnews;
pub mod nytimes;
pub mod theguardian;
pub mod washingtonpost;
pub mod yahoo;

use super::{Extracted, Http, Result};

/// The extractors dx has, for `dx extractors`.
pub const NAMES: &[&str] = &[
    "youtube", "youtube:playlist", "youtube:tab", "youtube:search", "vimeo", "vimeo:playlist", "dailymotion", "twitch", "streamable",
    "twitter", "reddit", "bluesky", "tiktok", "instagram", "facebook", "soundcloud", "bandcamp", "archive.org",
    "bilibili", "biliintl", "imgur", "telegram", "peertube", "peertube:playlist", "jwplatform", "brightcove", "wistia", "kaltura",
    "vidyard", "loom", "kick:live", "kick:vod", "kick:clip", "odysee", "mixcloud", "coub", "ted", "niconico", "bitchute",
    "9gag", "pinterest", "tumblr", "mastodon", "threads", "linkedin", "giphy", "tenor", "flickr", "medaltv", "patreon",
    "substack", "googledrive", "dropbox", "onedrive", "mediafire", "pixeldrain", "catbox", "wetransfer", "mega",
    "rutube", "vk", "odnoklassniki", "dzen.ru", "naver", "soop", "vidio",
    "ardmediathek", "zdf", "arte",
    "francetv", "raiplay", "rai", "rtve", "svtplay", "nrk", "drtv",
    "yle_areena", "cbc", "pbs",
    "cspan", "nhkworld", "cnn", "bbc",
    // Podcasts and audio.
    "rss", "apple:podcasts", "audius", "audius:playlist", "audius:album", "audius:artist", "hearthis.at",
    "hearthis.at:artist", "audioboom", "audioboom:channel", "iheartradio", "iheartradio:podcast", "tunein:station",
    "tunein:podcast", "tunein:podcast:program", "freesound", "jamendo", "jamendo:album", "castbox", "castbox:channel",
    "pocketcasts", "pocketcasts:podcast", "spreaker", "spreaker:show", "buzzsprout", "libsyn", "spotify",
    // Player platforms.
    "cloudflarestream", "mux", "bunnycdn", "apivideo", "videopress", "panopto", "panopto:playlist", "vhx:embed", "dacast:vod", "dacast:playlist", "uplynk", "sproutvideo", "ustream", "ustream:channel", "box", "googlephotos", "googlephotos:album", "icloud:sharedalbum", "yuja", "viloud", "viloud:channel", "spotlightr",
    // Live, social and education.
    "picarto", "picarto:vod", "bilibili:live", "acfun", "huya:video", "huya:live", "steam", "snapchat:spotlight", "redgifs", "ifunny", "imgflip", "nasa:library", "nasa:plus", "nebula:video", "bigthink", "capcut:template",
    // News.
    "nbcnews", "cbsnews", "anvato", "abcnews", "abcnews:video", "foxnews", "foxnews:article", "yahoo", "washingtonpost", "washingtonpost:article", "nytimes", "nytimes:article", "theguardian:podcast", "aljazeera", "dw", "dailymail", "independent", "cnbc", "bloomberg",
    "generic",
    // -- ported in batches (generated by gen_names.py) --
    "10play", "10play:season", "17live", "17live:clip", "17live:vod", "1News", "1tv", "1tv:live", "23video",
    "24tv.ua", "3qsdn", "3sat", "56.com", "9c9media", "ADN", "ADNSeason", "APA", "ARDAudiothek",
    "ARDAudiothekPlaylist", "ARDMediathekCollection", "AbemaTV", "AbemaTVTitle", "AcFunBangumi",
    "AcademicEarth:Course", "AdultSwim", "AitubeKZVideo", "AliExpressLive", "Allocine", "Allstar", "AllstarProfile",
    "Alura", "AluraCourse", "AmadeusTV", "Amara", "AmazonMiniTV", "AmericasTestKitchenSeason", "Angel", "Art19",
    "Art19Show", "AsobiStage", "AtresPlayer", "AudiMedia", "Audiodraft", "BaiduVideo", "BanBye", "BanByeChannel",
    "Bandcamp:user", "Bandcamp:weekly", "Bandlab", "BandlabPlaylist", "BannedVideo", "Beeg", "BerufeTV", "Bigo",
    "BiliBiliBangumi", "BilibiliAudio", "BilibiliCheese", "BioBioChileTV", "BitChuteChannel", "Bitmovin",
    "BlackboardCollaborate", "BostonGlobe", "BoxCastVideo", "Bpb", "BrightcoveNew", "Brilliantpala", "Bundestag",
    "CAM4", "CCMA", "CCTV", "CDA", "CDAFolder", "CGTN", "CJSW", "CNNIndonesia", "CTVNews", "CamFMEpisode",
    "CanalAlpha", "Canalplus", "Canalsurmas", "CeskaTelevize", "CharlieRose", "Chilloutzone", "CinetecaMilano",
    "Cineverse", "CineverseDetails", "CiscoLiveSearch", "Clipchamp", "CloudyCDN", "Clyp", "Corus", "CozyTV",
    "Cracked", "Craftsy", "CrooksAndLiars", "CrowdBunker", "CrowdBunkerChannel", "Crtvg", "CtsNews",
    "CultureUnplugged", "CybraryCourse", "DRBonanza", "DctpTv", "DigitalConcertHall", "Digiteka",
    "DiscogsReleasePlaylist", "Disney", "DrTalks", "DropoutSeason", "Duoplay", "ERRArhiiv", "ERRJupiter", "ESPN",
    "ESPNCricInfo", "EUScreen", "ElTreceTV", "Elonet", "Epicon", "EpiconSeries", "EpidemicSound", "EroProfile",
    "EroProfile:album", "EttuTv", "Eurosport", "FOX9", "Fathom", "Fifa", "FilmArchiv", "FilmOn", "FilmOnChannel",
    "Floatplane", "FloatplaneChannel", "FrancaisFacile", "FranceCulture", "FreeTv", "FreeTvMovies", "FrontendMasters",
    "FrontendMastersCourse", "FuyinTV", "GBNews", "Gab", "Gaia", "GameDevTVDashboard", "GameStar", "GediDigital",
    "GeniusLyrics", "GetCourseRu", "GetCourseRuPlayer", "Gettr", "GettrStreaming", "GiantBomb", "Glide",
    "GlobalPlayerAudio", "GlobalPlayerAudioEpisode", "GlobalPlayerLive", "GlobalPlayerLivePlaylist",
    "GlobalPlayerVideo", "Globo", "GloboArticle", "Go", "GoToStage", "GodResource", "Golem", "Graspop", "Groupon",
    "HRTiPlaylist", "Harpodeon", "HiDive", "HistoricFilms", "HitRecord", "HollywoodReporterPlaylist", "Holodex",
    "Huajiao", "Hungama", "HungamaAlbumPlaylist", "HungamaSong", "Hytale", "IGNArticle", "IGNVideo", "ITProTV",
    "ITProTVCourse", "Icareus", "IdagioTrack", "IlPost", "Ina", "InfoQ", "IslamChannel", "IslamChannelSeries",
    "Ixigua", "JTBC", "JTBC:program", "Kenh14Playlist", "Kenh14Video", "KickStarter", "KikaPlaylist", "KinoPoisk",
    "Kommunetv", "KompasVideo", "Ku6", "KukuluLive", "LCI", "LRTRadio", "LRTStream", "LSMLREmbed", "LSMReplay", "Le",
    "LePlaylist", "LearningOnScreen", "Lecturio", "LecturioCourse", "LecturioDeCourse", "LiTV", "LifeNews",
    "ListenNotes", "Livestreamfails", "Locipo", "LocipoPlaylist", "Loco", "MBN", "MDR", "MLB", "MLBArticle", "MLBTV",
    "MainStreaming", "MangoTV", "MatchTV", "MatchiTV", "MediaWorksNZVOD", "Medialaan", "Mediaset", "MediasetShow",
    "Mediasite", "Medici", "Meipai", "Metacritic", "MicrosoftBuild", "MicrosoftEmbed", "MicrosoftLearnEpisode",
    "MicrosoftLearnPlaylist", "MicrosoftMedius", "Mixch", "MixchArchive", "MixchMovie", "Mixlr", "MixlrRecording",
    "MochaVideo", "MovingImage", "MujRozhlas", "MuseAI", "MuseScore", "Mx3", "MySpace", "MySpace:album", "MySpass",
    "Mzaalo", "N1Info:article", "N1InfoAsset", "NBC", "NBCStations", "NFHSNetwork", "NOSNLArticle", "NPO", "NTSLive",
    "NYTimesCookingGuide", "NYTimesCookingRecipe", "NZOnScreen", "NZZ", "NascarClassics", "Nate", "NateProgram",
    "NekoHacker", "NestClip", "NetAppCollection", "Netzkino", "Newgrounds", "Newgrounds:playlist", "Newgrounds:user",
    "Nexx", "NhkForSchoolBangumi", "NhkForSchoolProgramList", "NhkForSchoolSubject", "NhkRadiru", "NhkRadiruLive",
    "NinaProtocol", "Nintendo", "Nitter", "NobelPrize", "NoicePodcast", "Nova", "NovaEmbed", "NovaPlay",
    "NubilesPorn", "Nuvid", "OfTV", "OfTVPlaylist", "OlympicsReplay", "OnDemandChinaEpisode", "OnDemandKorea",
    "OnDemandKoreaProgram", "OnePlacePodcast", "Opencast", "OpencastPlaylist", "PRXAccount", "PRXSeries", "PRXStory",
    "PacktPub", "PacktPubCourse", "PalcoMP3:artist", "PalcoMP3:song", "Parler", "PerformGroup", "PhilharmonieDeParis",
    "Piksel", "Platzi", "PlatziCourse", "PlaySuisse", "PlayerFm", "PodbayFM", "Podchaser", "PokerGoCollection",
    "PolsatGo", "PopcornTV", "Popcorntimes", "PornFlip", "Pornbox", "Pr0gramm", "PrankCast", "PrankCastPost",
    "PremiershipRugby", "Pyvideo", "QDance", "QingTing", "RCTIPlus", "RCTIPlusSeries", "RTDocumentry",
    "RTDocumentryPlaylist", "RTNews", "RTP", "RTRFM", "RTVCKaltura", "RTVCPlay", "RTVCPlayEmbed", "Radio1Be",
    "RadioFranceLive", "RadioFranceProgramSchedule", "RadioRadicale", "RadioZetPodcast", "RayWenderlich",
    "RayWenderlichCourse", "RbgTum", "RbgTumCourse", "RedBullTV", "ReverbNation", "RideHome", "RinseFM",
    "RinseFMArtistPlaylist", "Rokfin", "RoosterTeeth", "RoosterTeethSeries", "RottenTomatoes", "RoyaLive", "Rozhlas",
    "RozhlasVltava", "RudoVideo", "Rumble", "RumbleChannel", "RumbleEmbed", "Ruptly", "S4CSeries", "SBS", "SPWN",
    "SPWNCrew", "SRGSSR", "SampleFocus", "Sangiin", "SaucePlus", "SaucePlusChannel", "Screen9", "Screencast",
    "ScreencastOMatic", "Screencastify", "ScrippsNetworks", "Scrolller", "SeznamZpravy", "SeznamZpravyArticle",
    "ShemarooMe", "ShugiinItvLive", "ShugiinItvLiveRoom", "ShugiinItvVod", "Skeb", "SlidesLive", "Slutload", "Sohu",
    "SonyLIV", "SonyLIVSeries", "SovietsClosetPlaylist", "Sport5", "StagePlusVODConcert", "StoryFire", "Streaks",
    "StreetVoice", "Subsplash", "SunPorno", "SztvHu", "TBS", "TF1", "TMZ", "TV2", "TV2Article", "TV2DK",
    "TV2DKBornholmPlay", "TVANouvellesArticle", "TVC", "TVIPlayer", "TVPlayHome", "TVer", "Teachable",
    "TeachableCourse", "TeamTreeHouse", "Teamcoco", "Tele13", "Tele5", "TeleBruxelles", "TeleQuebecLive",
    "TeleQuebecVideo", "TelecaribePlay", "Telecinco", "Telegraaf", "Telewebion", "TennisTV", "TheChosen",
    "ThisAmericanLife", "ThreeSpeak", "ThreeSpeakUser", "ToonGoggles", "TrtCocukVideo", "TrueID", "TubeTuGraz",
    "TubeTuGrazSeries", "Tvigle", "Tweakers", "TwitCasting", "TwitCastingUser", "UDNEmbed", "URPlay", "USANetwork",
    "UlizaPlayer", "Unistra", "VODPlatform", "VRT", "Veo", "Vevo", "VevoPlaylist", "ViMP", "ViMP:Playlist", "VidLii",
    "Videa", "Vidflex", "VidioLive", "VidioPremier", "Vidly", "ViewLift", "ViewLiftEmbed", "Viidea", "Vocaroo", "WSJ",
    "WWE", "WatchESPN", "WeVidi", "WebOfStories", "WebOfStoriesPlaylist", "Webcaster", "Whyp", "WimTV",
    "WorldStarHipHop", "WyborczaPodcast", "Xinpianchang", "YandexDisk", "YandexVideo", "Yappy", "YappyProfile",
    "YouNowChannel", "YouNowLive", "YouNowMoment", "ZaikoETicket", "Zapiks", "ZetlandDKArticle", "Zype", "abc.net.au",
    "abc.net.au:iview", "abc.net.au:iview:showseries", "abcotvs", "abcotvs:clips", "acast", "acast:channel",
    "adobetv", "alibaba", "altcensored:channel", "amazonreviews", "amazonstore", "ant1newsgr:article", "antenna",
    "aparat", "apple:music:connect", "ard", "arte:category", "arte:playlist", "asobichannel", "asobichannel:tag",
    "audiomack", "audiomack:album", "bbc.co.uk", "bbc.co.uk:article", "bbc.co.uk:iplayer:episodes",
    "bbc.co.uk:iplayer:group", "bbc.co.uk:playlist", "bfmtv:article", "bibeltv:series", "bild", "biliIntl:series",
    "blerp", "blogger.com", "boosty", "buzzfeed", "caltrans", "canalc2.tv", "caracoltv-play", "cbc.ca",
    "cbc.ca:listen", "cbc.ca:player:playlist", "cbsnews:live", "chzzk:live", "chzzk:video", "ciscowebex", "condenast",
    "cpac:playlist", "curiositystream", "dangalplay", "dangalplay:season", "daystar:clip", "dlf", "dlf:corpus",
    "dlive:stream", "dlive:vod", "douyin", "drtv:live", "dvtv", "dzen.ru:channel", "ebay", "ebay:live",
    "egghead:course", "egghead:lesson", "eggs:artist", "eggs:single", "elpais", "eplus", "ertflix",
    "europarl:webstream", "expressen", "facebook:ads", "faz.net", "fox", "fptplay", "gamespot", "gaskrank",
    "gem.cbc.ca:content", "gem.cbc.ca:live", "gem.cbc.ca:playlist", "glomex:embed", "goodgame:stream", "gronkh",
    "gronkh:feed", "gronkh:vods", "hbo", "heise", "hgtv.com:show", "hotstar", "hotstar:series", "hrfernsehen",
    "huffpost", "hypem", "ign.com", "iltalehti", "imdb", "imdb:list", "instagram:story", "instagram:tag",
    "iq.com:album", "iqiyi", "israelnationalnews", "itv", "itv:btcc", "ivi", "ivi:compilation", "ivideon", "ivoox",
    "iwara:playlist", "iwara:user", "kakao", "khanacademy:unit", "laracasts", "laracasts:series", "lastfm:playlist",
    "lbry:channel", "lbry:playlist", "lefigaro:section", "lego", "lemonde", "likee:user", "linkedin:events",
    "linkedin:learning", "linkedin:learning:course", "loc", "maariv.co.il", "mailru", "mailru:music",
    "mailru:music:search", "mangomolo:video", "massengeschmack.tv", "masters", "mave", "mave:channel", "media.ccc.de",
    "media.ccc.de:lists", "mediasite:catalog", "mediastream", "mellowfan", "mellowfan:capture", "mellowfan:channel",
    "mellowfan:channel:search", "mellowfan:playlist", "melonvod", "mewatch", "minds", "minds:channel", "minds:group",
    "mir24.tv", "mirrativ", "mirrativ:user", "mirrorcouk", "monstercat", "monstersiren", "msn", "mtg", "mxplayer",
    "mxplayer:season", "mxplayer:show", "n-tv.de", "nationalgeographic:tv", "nbcolympics", "ndr:embed:base",
    "nebula:channel", "nebula:media", "nebula:season", "nebula:subscriptions", "nest", "netease:mv",
    "netease:program", "netease:song", "newspicks", "nfb", "nfb:series", "nfl.com", "nfl.com:article",
    "nfl.com:plus:replay", "nhkworld:program", "nhl.com", "niconico:live", "nowness:playlist", "nowness:series",
    "npo.nl:radio", "npo.nl:radio:fragment", "npr", "nrlwatch", "ntv.ru", "ocw.mit.edu", "omnyfm:playlist",
    "omnyfm:show", "on24", "onet", "onet.tv:channel", "onsen", "orf:on", "orf:podcast", "orf:radio", "panopto:list",
    "parliamentlive.tv", "parlview", "parti:livestream", "parti:video", "patreon:campaign", "pbs:kids", "pearvideo",
    "peer.tv", "peloton", "phoenix.de", "photobucket", "pinterest:collection", "play.tv", "pluralsight",
    "pluralsight:course", "podbayfm:channel", "polskieradio:audition", "polskieradio:category", "polskieradio:legacy",
    "polskieradio:player", "polskieradio:podcast", "polskieradio:podcast:list", "pornhub", "pornotube", "presstv",
    "puhutv", "puhutv:serie", "qqmusic", "qqmusic:mv", "radiocanada", "radiofrance", "radiokapital:show", "radlive",
    "raiplay:playlist", "raiplaysound:playlist", "raisudtirol", "rcs", "rokfin:channel", "rokfin:stack", "rtl.nl",
    "rtve.es:live", "rtve.es:program", "rtvslo.si", "rtvslo.si:show", "rudovideo", "safari:course", "sapo",
    "sbs.co.kr", "sbs.co.kr:allvod_program", "sen", "senate.gov:isvp", "showroom:live", "showroom:vod",
    "simplecast:podcast", "sina", "skyit", "slideshare", "smotrim:live", "smotrim:playlist", "soop:catchstory",
    "soop:live", "soop:user", "soundcloud:set", "soundcloud:user", "soundgasm", "soundgasm:profile", "spankbang",
    "sporteurope", "sr:mediathek", "startrek", "steam:community:broadcast", "subsplash:playlist",
    "sverigesradio:episode", "svt:page", "svt:play:series", "taptap", "tarangplus:video", "tbsjp:playlist",
    "tbsjp:program", "techtv.mit.edu", "ted:playlist", "ted:series", "thesun", "theweatherchannel", "thisvid",
    "tiktok:collection", "tiktok:live", "tiktok:user", "tokfm:audition", "tokfm:podcast", "toutiao", "trtworld",
    "ttinglive", "tubitv", "tubitv:series", "tv.dfb.de", "tv8.it:playlist", "tvnoe", "tvp", "tvp:embed", "tvp:vod",
    "tvp:vod:series", "tvw", "tvw:news", "tvw:tvchannels", "twitch:clips", "twitch:stream", "twitch:vod",
    "twitter:amplify", "twitter:broadcast", "twitter:event", "twitter:spaces", "udemy", "udemy:course", "umg:de",
    "uol.com.br", "usatoday", "ustudio", "ustudio:embed", "video.arnes.si", "viu", "viu:ott", "viu:ott:indonesia",
    "viu:playlist", "vk:uservideos", "vk:wallpost", "vkplay", "volejtv:match", "voxmedia", "voxmedia:volume",
    "vrsquare", "wat.tv", "wdr", "wdr:page", "web.archive:youtube", "weibo", "weibo:user", "weverse",
    "weverse:moment", "whowatch", "wikimedia.org", "wppilot", "wppilot:channels", "wyborcza:video", "xboxclips",
    "xhamster", "xhamster:user", "xiaohongshu", "ximalaya", "ximalaya:album", "yahoo:japannews", "yandexmusic:track",
    "yfanefa", "youku", "youku:show", "youporn", "zan", "zdf:channel", "zenporn", "zhihu", "zingmp3",
    "zingmp3:liveradio", "zoom", "zoom:clips",
    // -- end of generated names --
];

macro_rules! route {
    ($url:expr, $http:expr, $($site:ident),+) => {
        $( if $site::matches($url) { return $site::extract($http, $url).await; } )+
    };
}

macro_rules! any_matches {
    ($url:expr, $($site:ident),+) => { false $( || $site::matches($url) )+ };
}

/// Whether a dedicated extractor (not `generic`) handles `url`.
pub fn claims(url: &str) -> bool {
    static WARM: std::sync::Once = std::sync::Once::new();
    WARM.call_once(|| warm(url));
    own_claims(url) || batches::claims(url)
}

/// Compiles every extractor's link patterns on a few threads at once. Each compiles its own on its first match, and
/// one after the other they cost a link about 0.2 s before anything starts (a plain file link too, since a site may
/// claim one); side by side it is about the slowest batch. A thread that can't start leaves its patterns to compile
/// on first use, as before.
fn warm(url: &str) {
    let mut jobs: Vec<fn(&str) -> bool> = vec![own_claims];
    jobs.extend_from_slice(batches::ALL_CLAIMS);
    let n = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    // Each thread takes the next batch not yet taken, so the slow ones spread out.
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..n {
            let (jobs, next) = (&jobs, &next);
            let _ = std::thread::Builder::new().spawn_scoped(s, move || {
                while let Some(f) = jobs.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    f(url);
                }
            });
        }
    });
}

/// The extractors written for dx before the batch ports.
fn own_claims(url: &str) -> bool {
    any_matches!(
        url, youtube, vimeo, dailymotion, twitch, streamable, twitter, reddit, bluesky, tiktok, instagram, facebook,
        soundcloud, bandcamp, archive_org, bilibili, bilibili_intl, imgur, telegram, jwplayer, brightcove, wistia, kaltura, vidyard,
        loom, kick, odysee, mixcloud, coub, ted, niconico, bitchute, ninegag, pinterest, tumblr, peertube, threads,
        linkedin, giphy, tenor, flickr, medaltv, patreon, substack, googledrive, dropbox, onedrive, mediafire,
        pixeldrain, catbox, wetransfer, mega, rutube, vk, okru, dzen, naver, soop, vidio, ard, zdf, arte, francetv, rai, rtve, svt, nrk, drtv, yle, cbc, pbs, cspan, nhk, cnn, bbc
    ) || audio_claims(url)
        || player_claims(url)
        || social2_claims(url)
        || news_claims(url)
}

/// News and magazine sites.
fn news_claims(url: &str) -> bool {
    any_matches!(
        url, nbcnews, cbsnews, anvato, abcnews, foxnews, yahoo, washingtonpost, nytimes, theguardian, aljazeera, dw, dailymail,
        independent, cnbc, bloomberg
    )
}

/// Podcast and audio sites.
fn audio_claims(url: &str) -> bool {
    any_matches!(
        url, feed, applepodcasts, audius, hearthis, audioboom, iheart, tunein, freesound, jamendo, castbox,
        pocketcasts, spreaker, buzzsprout, libsyn, spotify
    )
}

/// Video player platforms and hosts that other sites embed.
fn player_claims(url: &str) -> bool {
    any_matches!(
        url, cloudflarestream, mux, bunnycdn, apivideo, videopress, panopto, vhx, dacast, uplynk, sproutvideo, ustream, boxcom,
        googlephotos, icloud, yuja, viloud, spotlightr
    )
}

/// Live, social and education sites.
fn social2_claims(url: &str) -> bool {
    any_matches!(url, picarto, bilibili_live, acfun, huya, steam, snapchat, redgifs, ifunny, imgflip, nasa, nebula, bigthink, capcut)
}

pub async fn extract_once(http: &Http, url: &str) -> Result<Extracted> {
    route!(
        url, http, youtube, vimeo, dailymotion, twitch, streamable, twitter, reddit, bluesky, tiktok, instagram,
        facebook, soundcloud, bandcamp, archive_org, bilibili, bilibili_intl, imgur, telegram, jwplayer, brightcove, wistia, kaltura,
        vidyard, loom, kick, odysee, mixcloud, coub, ted, niconico, bitchute, ninegag, pinterest, tumblr, threads,
        linkedin, giphy, tenor, flickr, medaltv, patreon, substack, googledrive, dropbox, onedrive, mediafire,
        pixeldrain, catbox, wetransfer, mega, rutube, vk, okru, dzen, naver, soop, vidio, ard, zdf, arte, francetv, rai, rtve, svt, nrk, drtv, yle, cbc, pbs, cspan, nhk, cnn, bbc
    );
    route!(
        url, http, feed, applepodcasts, audius, hearthis, audioboom, iheart, tunein, freesound, jamendo, castbox,
        pocketcasts, spreaker, buzzsprout, libsyn, spotify
    );
    route!(
        url, http, cloudflarestream, mux, bunnycdn, apivideo, videopress, panopto, vhx, dacast, uplynk, sproutvideo, ustream,
        boxcom, googlephotos, icloud, yuja, viloud, spotlightr
    );
    route!(url, http, picarto, bilibili_live, acfun, huya, steam, snapchat, redgifs, ifunny, imgflip, nasa, nebula, bigthink, capcut);
    route!(
        url, http, nbcnews, cbsnews, anvato, abcnews, foxnews, yahoo, washingtonpost, nytimes, theguardian, aljazeera, dw, dailymail,
        independent, cnbc, bloomberg
    );
    // Sites ported from yt-dlp in batches (`batches/bNN`).
    if let Some(r) = batches::extract(http, url).await {
        return r;
    }
    // PeerTube runs on any host, so its links are recognised by shape; a look-alike elsewhere goes on to `generic`.
    if peertube::matches(url) {
        match peertube::extract(http, url).await {
            Err(e) if e.code == peertube::NOT_PEERTUBE => {}
            other => return other,
        }
    }
    // Mastodon too (`<host>/@user/<id>`).
    if mastodon::matches(url) {
        match mastodon::extract(http, url).await {
            Err(e) if e.code == mastodon::NOT_MASTODON => {}
            other => return other,
        }
    }
    generic::extract(http, url).await
}
