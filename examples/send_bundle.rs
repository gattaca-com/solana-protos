//! Prints the tip accounts and next connected leaders, then sends the given
//! signed transactions (one per file, raw or base64) as one bundle.
//!
//! With `KEYPAIR` set to a registered searcher's keypair file, it first
//! authenticates and sends every request with the access token.
//!
//! ```sh
//! KEYPAIR=searcher.json cargo run --example send_bundle -- https://sol-ams.titanbuilder.xyz [<tx file>...]
//! ```

use std::{env, error::Error, fs};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use sol_protos::{
    auth::{
        GenerateAuthChallengeRequest, GenerateAuthTokensRequest, Role,
        auth_service_client::AuthServiceClient,
    },
    bundle::Bundle,
    packet::Packet,
    searcher::{
        ConnectedLeadersRequest, GetTipAccountsRequest, SendBundleRequest,
        searcher_service_client::SearcherServiceClient,
    },
};
use solana_keypair::{Keypair, Signer as _, read_keypair_file};
use tonic::{
    Code, Request,
    transport::{Channel, ClientTlsConfig},
};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let url = args
        .next()
        .ok_or("usage: send_bundle <url> [<tx file>...]")?;
    let channel = Channel::from_shared(url)?
        .tls_config(ClientTlsConfig::new().with_enabled_roots())?
        .connect()
        .await?;
    let keypair = env::var_os("KEYPAIR").map(read_keypair_file).transpose()?;
    let mut token = None;
    if let Some(keypair) = &keypair {
        token = Some(authenticate(channel.clone(), keypair).await?);
    }
    let mut searcher = SearcherServiceClient::new(channel.clone());

    let tips = searcher
        .get_tip_accounts(authorized(GetTipAccountsRequest {}, &token))
        .await?
        .into_inner()
        .accounts;
    println!("tip accounts: {}", tips.join(" "));

    let leaders = searcher
        .get_connected_leaders(authorized(ConnectedLeadersRequest {}, &token))
        .await?
        .into_inner()
        .connected_validators;
    let mut next: Vec<_> = leaders
        .iter()
        .filter_map(|(identity, slots)| Some((*slots.slots.first()?, identity)))
        .collect();
    next.sort_unstable();
    for (slot, identity) in next.iter().take(5) {
        println!("leader {slot} {identity}");
    }

    let packets = args
        .map(|path| {
            let bytes = fs::read(&path)?;
            let data = std::str::from_utf8(&bytes)
                .ok()
                .and_then(|text| BASE64.decode(text.trim()).ok())
                .unwrap_or(bytes);
            Ok(Packet { data, meta: None })
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    if packets.is_empty() {
        return Ok(());
    }
    let request = SendBundleRequest {
        bundle: Some(Bundle {
            packets,
            ..Default::default()
        }),
    };
    let mut response = searcher
        .send_bundle(authorized(request.clone(), &token))
        .await;
    // A token is valid only on the endpoint that issued it, and that endpoint
    // can invalidate it at any time. On `Unauthenticated` for a token that
    // should be valid, run the auth flow again against the same endpoint and
    // retry. Do this for every authenticated call.
    if let (Err(status), Some(keypair)) = (&response, &keypair)
        && status.code() == Code::Unauthenticated
    {
        token = Some(authenticate(channel, keypair).await?);
        response = searcher.send_bundle(authorized(request, &token)).await;
    }
    println!("bundle sent: {}", response?.into_inner().uuid);
    Ok(())
}

/// Signs a challenge with the searcher's keypair and returns an access token.
async fn authenticate(channel: Channel, keypair: &Keypair) -> Result<String, Box<dyn Error>> {
    let mut auth = AuthServiceClient::new(channel);
    let pubkey = keypair.pubkey();
    let challenge = auth
        .generate_auth_challenge(GenerateAuthChallengeRequest {
            role: Role::Searcher as i32,
            pubkey: pubkey.to_bytes().to_vec(),
        })
        .await?
        .into_inner()
        .challenge;
    let challenge = format!("{pubkey}-{challenge}");
    let signature = keypair.sign_message(challenge.as_bytes());
    let token = auth
        .generate_auth_tokens(GenerateAuthTokensRequest {
            challenge,
            client_pubkey: pubkey.to_bytes().to_vec(),
            signed_challenge: signature.as_ref().to_vec(),
        })
        .await?
        .into_inner()
        .access_token
        .ok_or("no access token")?
        .value;
    Ok(token)
}

/// Adds `authorization: Bearer <token>` when authenticated.
fn authorized<T>(message: T, token: &Option<String>) -> Request<T> {
    let mut request = Request::new(message);
    if let Some(token) = token {
        let value = format!("Bearer {token}").parse().expect("token is ascii");
        request.metadata_mut().insert("authorization", value);
    }
    request
}
