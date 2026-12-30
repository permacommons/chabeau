//! Signs in to MCP servers in the background.

use super::ExecutorContext;
use crate::app::mcp_sign_in::{SignInClient, SignInRequest, SignInUpdate};
use crate::app::{AppActionContext, AppActionDispatcher, StreamingAction};
use crate::core::mcp_auth::McpTokenStore;
use crate::core::oauth::{discover_oauth, store_grant, OAuthClient, SignIn};
use crate::utils::browser::open_in_browser;
use reqwest::Url;

pub fn spawn_mcp_sign_in(
    context: ExecutorContext,
    request: SignInRequest,
    client: Option<SignInClient>,
) {
    let reporter = Reporter {
        dispatcher: context.dispatcher.clone(),
        context: context.action_context(),
        request,
    };
    let store = McpTokenStore::new();
    tokio::spawn(async move {
        let cancel = reporter.request.cancel.clone();
        let open = |url: &Url| reporter.open_browser(url);
        tokio::select! {
            _ = cancel.cancelled() => {}
            update = sign_in(&reporter, client, &store, open) => reporter.send(update),
        }
    });
}

#[derive(Clone)]
struct Reporter {
    dispatcher: AppActionDispatcher,
    context: AppActionContext,
    request: SignInRequest,
}

impl Reporter {
    fn send(&self, update: SignInUpdate) {
        let request = self.request.clone();
        let action = StreamingAction::McpSignInUpdated {
            request: Box::new(request),
            update,
        };
        self.dispatcher.dispatch_many([action], self.context);
    }

    fn open_browser(&self, url: &Url) {
        let (reporter, url) = (self.clone(), url.clone());
        tokio::task::spawn_blocking(move || {
            if let Err(err) = open_in_browser(&url) {
                reporter.send(SignInUpdate::BrowserFailed(url, err.to_string()));
            }
        });
    }
}

/// Returns the last update for now.
async fn sign_in(
    reporter: &Reporter,
    client: Option<SignInClient>,
    store: &McpTokenStore,
    open: impl FnOnce(&Url),
) -> SignInUpdate {
    let server = &reporter.request.server;
    let (sign_in, client) = match client {
        Some(client) => {
            let client_id = client.id.clone();
            match use_client(client).await {
                Ok(ready) => ready,
                Err((sign_in, problem)) => {
                    return SignInUpdate::NeedsClient {
                        sign_in,
                        problem,
                        client_id,
                    }
                }
            }
        }
        None => {
            let sign_in = match prepare(&reporter.request, store).await {
                Ok(sign_in) => Box::new(sign_in),
                Err(err) => return SignInUpdate::Finished(Err(err)),
            };
            let client = match sign_in.known_client.clone() {
                Some(client) => Ok(client),
                None => sign_in.identify().await,
            };
            match client {
                Ok(client) => (sign_in, client),
                Err(problem) => {
                    return SignInUpdate::NeedsClient {
                        sign_in,
                        problem,
                        client_id: String::new(),
                    }
                }
            }
        }
    };
    let show = |url: &Url| {
        reporter.send(SignInUpdate::Waiting(url.clone()));
        open(url);
    };
    let grant = sign_in.finish(&client, show).await;
    let stored = grant.and_then(|grant| {
        store_grant(store, &server.id, &grant).map_err(|err| format!("Can't store it: {err}"))
    });
    SignInUpdate::Finished(stored)
}

async fn prepare(request: &SignInRequest, store: &McpTokenStore) -> Result<SignIn, String> {
    let discovery = discover_oauth(&request.server).await;
    let discovery = discovery.map_err(|err| err.to_string())?;
    let discovery = discovery.ok_or("The server doesn't offer to sign in with the browser. It may need an access token, which you can enter in its settings")?;
    let previous = store.get_oauth_grant(&request.server.id);
    let previous = previous.map_err(|err| err.to_string())?;
    SignIn::new(discovery, previous.as_ref(), &request.scope, None, true).await
}

async fn use_client(
    client: SignInClient,
) -> Result<(Box<SignIn>, OAuthClient), (Box<SignIn>, String)> {
    let mut sign_in = client.sign_in;
    if let Err(problem) = sign_in.use_port(client.port).await {
        return Err((sign_in, problem));
    }
    match sign_in.client(&client.id, &client.secret) {
        Ok(client) => Ok((sign_in, client)),
        Err(problem) => Err((sign_in, problem)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::actions::AppAction;
    use crate::core::oauth::tests::MockServer;
    use serde_json::json;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    async fn mock_server() -> MockServer {
        let mock = MockServer::start().await;
        mock.set("/mcp", 401, json!({}));
        let resource = json!({
            "resource": format!("{}/mcp", mock.url),
            "authorization_servers": [mock.url.clone()],
        });
        mock.set("/.well-known/oauth-protected-resource/mcp", 200, resource);
        mock.set("/token", 200, json!({"access_token": "a"}));
        let metadata = mock.metadata("");
        mock.set("/.well-known/oauth-authorization-server", 200, metadata);
        mock
    }

    fn reporter(mock: &MockServer) -> (Reporter, mpsc::UnboundedReceiver<String>) {
        let (actions, mut envelopes) = mpsc::unbounded_channel();
        let (sent, updates) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(crate::app::AppActionEnvelope { action, .. }) = envelopes.recv().await {
                if let AppAction::Streaming(StreamingAction::McpSignInUpdated {
                    update: SignInUpdate::Waiting(url),
                    ..
                }) = action
                {
                    let _ = sent.send(url.path().to_owned());
                }
            }
        });
        let request = SignInRequest {
            id: 1,
            server: mock.config(),
            scope: "write".into(),
            cancel: CancellationToken::new(),
        };
        let reporter = Reporter {
            dispatcher: AppActionDispatcher::new(actions),
            context: AppActionContext::default(),
            request,
        };
        (reporter, updates)
    }

    /// Answers like a browser in which the user agrees.
    fn agree(url: &Url) {
        let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(query["scope"], "write");
        let callback = format!("{}?state={}&code=c", query["redirect_uri"], query["state"]);
        tokio::spawn(reqwest::get(callback));
    }

    #[tokio::test]
    async fn users_are_asked_for_a_client_if_there_is_no_registration() {
        let mock = mock_server().await;
        let (reporter, mut updates) = reporter(&mock);
        let store = McpTokenStore::new_in_memory();
        let update = sign_in(&reporter, None, &store, |_| unreachable!()).await;
        let SignInUpdate::NeedsClient { sign_in: next, .. } = update else {
            panic!("expected a question");
        };

        // The port that the user entered is taken.
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = SignInClient {
            port: other.local_addr().unwrap().port(),
            sign_in: next,
            id: "mine".into(),
            secret: "secret".into(),
        };
        let update = sign_in(&reporter, Some(client), &store, |_| unreachable!()).await;
        let SignInUpdate::NeedsClient {
            sign_in: next,
            client_id,
            ..
        } = update
        else {
            panic!("expected the question again");
        };
        assert_eq!(client_id, "mine");

        client = SignInClient {
            port: next.port(),
            sign_in: next,
            id: client_id,
            secret: "secret".into(),
        };
        let update = sign_in(&reporter, Some(client), &store, agree).await;
        assert!(matches!(update, SignInUpdate::Finished(Ok(()))));
        assert_eq!(updates.recv().await.unwrap(), "/authorize");
        assert_eq!(store.get_token("alpha").unwrap().as_deref(), Some("a"));
        let grant = store.get_oauth_grant("alpha").unwrap().unwrap();
        assert_eq!(grant.client_id.as_deref(), Some("mine"));

        // The client is known now.
        let update = sign_in(&reporter, None, &store, agree).await;
        assert!(matches!(update, SignInUpdate::Finished(Ok(()))));
    }

    #[tokio::test]
    async fn chabeau_registers_itself_if_possible() {
        let mock = mock_server().await;
        let mut metadata = mock.metadata("");
        metadata["registration_endpoint"] = format!("{}/register", mock.url).into();
        mock.set("/.well-known/oauth-authorization-server", 200, metadata);
        mock.set(
            "/register",
            201,
            json!({"client_id": "automatic", "client_secret": "s"}),
        );
        let (reporter, _updates) = reporter(&mock);
        let store = McpTokenStore::new_in_memory();
        let update = sign_in(&reporter, None, &store, agree).await;
        assert!(matches!(update, SignInUpdate::Finished(Ok(()))));
        let grant = store.get_oauth_grant("alpha").unwrap().unwrap();
        assert_eq!(grant.client_id.as_deref(), Some("automatic"));
    }

    #[tokio::test]
    async fn servers_without_a_sign_in_are_reported() {
        let mock = MockServer::start().await;
        let (reporter, _updates) = reporter(&mock);
        let store = McpTokenStore::new_in_memory();
        let update = sign_in(&reporter, None, &store, |_| unreachable!()).await;
        assert!(matches!(update, SignInUpdate::Finished(Err(_))));
    }
}
