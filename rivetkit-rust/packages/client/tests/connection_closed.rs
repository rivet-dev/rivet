use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rivetkit_client::{
	Client, ClientConfig, ConnectionClosed, EncodingKind, GetOptions, TransportKind,
};
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::tungstenite::{
	handshake::server::{Request, Response},
	Message,
};

/// Accepts one actor WebSocket, sends `Init`, then drops the socket as soon as the client sends
/// a message, so the action it carries never gets a reply.
async fn drop_after_first_message_server() -> (String, tokio::task::JoinHandle<()>) {
	let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
	let endpoint = format!("http://{}", listener.local_addr().unwrap());
	let task = tokio::spawn(async move {
		let (stream, _) = listener.accept().await.unwrap();
		// Echo the first subprotocol, or the client rejects the handshake.
		let mut ws =
			tokio_tungstenite::accept_hdr_async(stream, |req: &Request, mut res: Response| {
				if let Some(first) = req
					.headers()
					.get("Sec-WebSocket-Protocol")
					.and_then(|v| v.to_str().ok())
					.and_then(|v| v.split(',').next())
				{
					res.headers_mut()
						.insert("Sec-WebSocket-Protocol", first.trim().parse().unwrap());
				}
				Ok(res)
			})
			.await
			.unwrap();
		let init = r#"{"body":{"tag":"Init","val":{"actorId":"a","connectionId":"c"}}}"#;
		ws.send(Message::Text(init.into())).await.unwrap();
		while let Some(Ok(msg)) = ws.next().await {
			if matches!(msg, Message::Text(_) | Message::Binary(_)) {
				break;
			}
		}
		// Dropping the stream closes TCP without a close frame.
	});
	(endpoint, task)
}

fn connect(endpoint: String) -> rivetkit_client::connection::ActorConnection {
	let client = Client::new(
		ClientConfig::new(endpoint)
			.disable_metadata_lookup(true)
			.transport(TransportKind::WebSocket)
			.encoding(EncodingKind::Json),
	);
	client
		.get("counter", vec!["a".to_string()], GetOptions::default())
		.unwrap()
		.connect()
}

#[tokio::test]
async fn action_fails_with_typed_error_when_socket_drops() {
	let (endpoint, server) = drop_after_first_message_server().await;
	let conn = connect(endpoint);

	let result = timeout(Duration::from_secs(5), conn.action("increment", vec![]))
		.await
		.expect("action hung after its socket dropped");

	conn.disconnect().await;
	server.abort();
	let error = result.expect_err("action succeeded without a reply");
	assert_eq!(
		error.downcast_ref::<ConnectionClosed>(),
		Some(&ConnectionClosed::SocketClosed),
		"{error:#}"
	);
}

#[tokio::test]
async fn action_after_disconnect_fails_instead_of_hanging() {
	let (endpoint, server) = drop_after_first_message_server().await;
	let conn = connect(endpoint);
	conn.disconnect().await;

	let result = timeout(Duration::from_secs(1), conn.action("increment", vec![]))
		.await
		.expect("action after disconnect() hung");

	server.abort();
	let error = result.expect_err("action succeeded after disconnect()");
	assert_eq!(
		error.downcast_ref::<ConnectionClosed>(),
		Some(&ConnectionClosed::Disconnected)
	);
}
