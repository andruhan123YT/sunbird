use sunbird::plugin::{
   discord::{
      RequestError,
      get,
   },
   host::{
      current_user,
      defer,
      sleep,
   },
   log::{
      Level,
      write,
   },
   storage,
   ui::notify,
};

/// The sessions already seen, by `id_hash`, under `seen:<user id>` for each
/// account.
const SEEN: &str = "seen:";
/// Before Phoenix's first request of its own there is no session to ask with.
const NOT_READY_RETRY_MS: u32 = 15_000;

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "interval",
      title = "Check every (minutes)",
      description = "How often to look for new sessions, from 1 to 60",
      default = 20.0
   )]
   interval: f64,
}

#[derive(sunbird_sdk::FromJson)]
struct Sessions {
   user_sessions: Vec<Session>,
}

#[derive(sunbird_sdk::FromJson)]
struct Session {
   id_hash:     String,
   client_info: Option<ClientInfo>,
}

#[derive(sunbird_sdk::FromJson)]
struct ClientInfo {
   os:       Option<String>,
   platform: Option<String>,
   location: Option<String>,
}

#[derive(sunbird_sdk::FromJson)]
struct RateLimit {
   retry_after: f64,
}

#[derive(sunbird_sdk::FromJson, sunbird_sdk::ToJson)]
struct Seen {
   ids: Vec<String>,
}

enum Checked {
   Done,
   NotReady,
   /// Discord's cooldown in milliseconds.
   RateLimited(u32),
}

/// Like "Windows · Discord Client · Berlin, Germany", skipping what Discord
/// left out.
fn describe(info: Option<&ClientInfo>) -> String {
   let parts = info
      .map(|client| [&client.os, &client.platform, &client.location])
      .into_iter()
      .flatten()
      .filter_map(|part| part.as_deref())
      .filter(|part| !part.is_empty())
      .collect::<Vec<_>>();
   if parts.is_empty() {
      "Unknown device".to_owned()
   } else {
      parts.join(" · ")
   }
}

#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_sign_loss,
   reason = "clamped to 1 to 60 minutes"
)]
fn interval_ms(minutes: f64) -> u32 {
   let clamped = if minutes.is_finite() {
      minutes.clamp(1.0, 60.0)
   } else {
      20.0
   };
   (clamped * 60_000.0) as u32
}

async fn check() -> Checked {
   let Some(me) = current_user() else {
      return Checked::NotReady;
   };
   let response = match get("/auth/sessions".to_owned()).await {
      Ok(response) => response,
      Err(RequestError::NoSessionYet) => return Checked::NotReady,
      Err(err) => {
         write(
            Level::Warn,
            &format!("session-notifier: listing sessions: {err:?}"),
         );
         return Checked::Done;
      },
   };
   if response.status == 429
      && let Some(limit) = RateLimit::parse(&response.body)
   {
      write(
         Level::Warn,
         "session-notifier: listing sessions: rate limited",
      );
      return Checked::RateLimited(interval_ms(limit.retry_after / 60.0));
   }
   if response.status != 200 {
      write(
         Level::Warn,
         &format!(
            "session-notifier: listing sessions: HTTP {}",
            response.status
         ),
      );
      return Checked::Done;
   }
   let Some(sessions) = Sessions::parse(&response.body) else {
      write(Level::Warn, "session-notifier: unexpected sessions body");
      return Checked::Done;
   };
   // An account switch during the request leaves a reply that belongs to the
   // previous account.
   if current_user() != Some(me) {
      return Checked::NotReady;
   }
   let key = format!("{SEEN}{me}");
   let stored = storage::get(&key).and_then(|text| {
      let parsed = Seen::parse(&text);
      if parsed.is_none() {
         write(
            Level::Warn,
            "session-notifier: stored sessions unreadable, starting over",
         );
      }
      parsed
   });
   // The first check on an account only records what is there, so turning the
   // plugin on doesn't announce every device already signed in.
   if let Some(stored) = stored {
      for session in sessions
         .user_sessions
         .iter()
         .filter(|session| !stored.ids.contains(&session.id_hash))
      {
         notify(
            "New login to your account",
            Some(&describe(session.client_info.as_ref())),
            true,
         );
      }
   }
   // Only current sessions are kept, so ended ones don't pile up.
   let current = Seen {
      ids: sessions
         .user_sessions
         .into_iter()
         .map(|session| session.id_hash)
         .collect(),
   };
   if let Err(err) = storage::set(&key, &current.to_json()) {
      write(
         Level::Warn,
         &format!("session-notifier: saving sessions: {err:?}"),
      );
   }
   Checked::Done
}

struct SessionNotifier;

#[sunbird_sdk::plugin(
   grants: [discord_read],
   settings: Options,
   description: "Notifies you when your account signs in on a new device",
   version: "1.0.0",
   author: "andruhan123YT, based on Vencord's BetterSessions by amia",
)]
impl Plugin for SessionNotifier {
   async fn init() -> Result<(), String> {
      defer(0, 0);
      Ok(())
   }

   async fn deferred(_tag: u32, _id: u64) {
      loop {
         let wait = match check().await {
            Checked::Done => interval_ms(Options::load().interval),
            Checked::NotReady => NOT_READY_RETRY_MS,
            Checked::RateLimited(cooldown) => cooldown.max(interval_ms(Options::load().interval)),
         };
         sleep(wait).await;
      }
   }
}
