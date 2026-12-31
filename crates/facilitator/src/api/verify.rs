//! `POST /v1/verify`: whether a request may be served, answered in the order of `spec/v1.md`
//! section 4.
//!
//! In three parts. [`look`] finds the invoice, in the transaction that accepts the call. Then the
//! chain is asked, while nothing is held. [`Look::finish`] puts what was read into the rows, decides
//! and marks the invoice as served, in one more transaction.
//!
//! Everything that is decided about payments is decided by [`invoice::apply`]. That the transaction a
//! proof names was not found, or could not be read, is no answer: the call goes on as if none had been
//! named. Why one was not read is a fixed text in the log, which does not say which one.

use std::sync::Arc;

use merchant_client::api::{Reason, VerifyAnswer, VerifyRequest};
use pay_core::invoice::State;
use zcash_watch::{SourceError, TXID_BYTES};

use super::*;
use crate::invoice::{Applied, ApplyError, ReadError};
use crate::verify::{check_digest, load_invoice, serve_once, Loaded, Reading, ReadingNumber};
use crate::watch::{agrees, apply_known, covers, store_reports};

/// The one answer for a caller that has no valid nonce for its request, whatever it lacks.
const NO_VALID_NONCE: VerifyAnswer = VerifyAnswer::Refused {
    reason: Reason::NoValidNonce,
};

const UNDER_REVIEW: VerifyAnswer = VerifyAnswer::Refused {
    reason: Reason::UnderReview,
};

/// A transaction to be read, with the number of that reading.
type Question = ([u8; TXID_BYTES], ReadingNumber);

/// An invoice of the caller, for the request it sent, that was not served, and what to ask the chain
/// for it.
pub(super) struct Look {
    merchant: MerchantId,
    loaded: Loaded,
    tip: u32,
    since: ReadingNumber,
    stored: Vec<Question>,
    /// The transaction the proof names, when it is not one of `stored`.
    named: Option<Question>,
}

/// What the chain said.
struct Read {
    covered: bool,
    /// Of the payments that were stored, those that could be read.
    stored: Vec<Reading>,
    named: Option<Reading>,
}

fn written(answer: &VerifyAnswer) -> Result<Vec<u8>, Stop> {
    super::written(serde_json::to_vec(answer))
}

/// The first part. What is to be asked is taken from `questions` here.
pub(super) fn look<S, C, W>(
    config: &Config<S, C, W>,
    tx: &Transaction<'_>,
    merchant: MerchantId,
    now_ms: u64,
    body: &[u8],
    questions: &mut Questions,
) -> Result<Next, Stop> {
    let asked: VerifyRequest = api::read(body).map_err(|_| Refusal::Body)?;
    // Before the nonce is looked for, so that no answer for want of a tip says anything of it.
    let (tip, _) = tip(tx)?;
    let loaded = load_invoice(tx, merchant, asked.nonce.as_str(), tip)?
        .filter(|loaded| check_digest(&loaded.invoice, asked.request_digest.bytes()));
    let Some(loaded) = loaded else {
        return Ok(Next::Answer(written(&NO_VALID_NONCE)?));
    };
    if loaded.is_served {
        return Ok(Next::Answer(written(&VerifyAnswer::AlreadyServed)?));
    }

    let payments = invoice::stored_payments(tx, loaded.id)?;
    if !questions.take_stored(merchant, payments.len(), now_ms) {
        // The rows stay as they are, and they serve nothing.
        let answer = match loaded.invoice.state {
            State::UnderReview => written(&UNDER_REVIEW)?,
            _ => not_yet(config, &loaded.invoice)?,
        };
        return Ok(Next::Answer(answer));
    }
    let since = invoice::next_reading(tx)?;
    let mut stored = Vec::new();
    for payment in payments {
        stored.push((payment.txid, invoice::next_reading(tx)?));
    }
    let named = asked.txid.as_ref().and_then(txid::stored);
    let named = named.filter(|txid| !stored.iter().any(|(known, _)| known == txid));
    let named = match named {
        Some(txid) if questions.take_named(merchant, loaded.id, now_ms) => {
            Some((txid, invoice::next_reading(tx)?))
        }
        _ => None,
    };
    Ok(Next::Look(Box::new(Look {
        merchant,
        loaded,
        tip,
        since,
        stored,
        named,
    })))
}

impl Look {
    /// The rest of the call. `deadline` is the one of the whole call.
    pub(super) async fn finish<S, C, W>(
        self,
        service: Arc<Service<S, C, W>>,
        deadline: Instant,
    ) -> Result<Vec<u8>, Stop>
    where
        S: Settlement + Send + Sync + 'static,
        C: ChainSource + Send + Sync + 'static,
        W: AccountKeys + Birthdays + Send + Sync + 'static,
    {
        // Half of what is left, so that a source that does not answer leaves the time to decide
        // without it.
        let left = deadline.saturating_duration_since(Instant::now());
        let read = self
            .read(&service.config, Instant::now() + left / 2)
            .await?;
        let held = timeout_at(deadline, Arc::clone(&service.held).lock_owned()).await;
        let Ok(mut held) = held else {
            return self.not_yet(&service.config);
        };
        // As in `call`: not under the deadline.
        let decided = tokio::task::spawn_blocking(move || {
            let decided = held
                .db
                .write(|tx| self.decide(tx, &service.config, deadline, &read));
            match decided {
                // The caller has a valid nonce, and is told to come again as in any other case in
                // which nothing can be said yet.
                Err(Stop::Refused(Refusal::Busy)) => self.not_yet(&service.config),
                decided => decided,
            }
        });
        decided.await.map_err(|_| Stop::Failed("task"))?
    }

    /// The payments that are stored first, and then the one the proof names. All with the key of the
    /// account that the calling merchant is paid in.
    async fn read<S, C, W>(&self, config: &Config<S, C, W>, until: Instant) -> Result<Read, Stop>
    where
        S: Sync,
        C: ChainSource + Sync,
        W: AccountKeys + Birthdays + Sync,
    {
        let account = self.loaded.account;
        let birthday = config.wallet.birthday(account);
        let birthday = birthday.map_err(|_| Stop::Failed("wallet"))?;
        let mut stored = Vec::new();
        let mut named = None;
        for (txid, number) in self.stored.iter().chain(&self.named) {
            let (chain, wallet) = (&config.chain, &config.wallet);
            let answer = invoice::read_transaction(chain, wallet, account, txid, *number, self.tip);
            let reading = match timeout_at(until, answer).await {
                Ok(Ok(reading)) => reading,
                Ok(Err(error)) => {
                    not_read(cause_of(&error));
                    continue;
                }
                Err(_) => {
                    not_read(NO_ANSWER);
                    continue;
                }
            };
            if self.named.is_some_and(|(_, of_named)| of_named == *number) {
                named = Some(reading);
            } else {
                stored.push(reading);
            }
        }
        Ok(Read {
            covered: covers(birthday, self.loaded.invoice.issued_height),
            stored,
            named,
        })
    }

    /// The last part. Nothing before it counts: whether the nonce is still valid and was not served
    /// is asked again here, in the transaction that marks it.
    fn decide<S, C, W>(
        &self,
        tx: &Transaction<'_>,
        config: &Config<S, C, W>,
        deadline: Instant,
        read: &Read,
    ) -> Result<Vec<u8>, Stop> {
        // The wait for another writer of the database is over here.
        if Instant::now() >= deadline {
            return Err(Refusal::Busy.into());
        }
        let now_ms = (config.clock)();
        let (tip, tip_read_ms) = tip(tx)?;
        let nonce = &self.loaded.invoice.nonce;
        let Some(loaded) = load_invoice(tx, self.merchant, nonce, tip)? else {
            return written(&NO_VALID_NONCE);
        };
        if loaded.is_served {
            return written(&VerifyAnswer::AlreadyServed);
        }

        let applied = self.apply(tx, &config.params, read)?;
        let now_i64 = i64::try_from(now_ms).map_err(|_| Stop::Failed("clock"))?;
        store_reports(tx, &applied, loaded.id, now_i64)?;
        if applied.state == State::UnderReview {
            return written(&UNDER_REVIEW);
        }
        let served_by = applied.served_by.filter(|_| {
            applied.state.is_servable() && config.params.tip_is_recent(tip_read_ms, now_ms)
        });
        let Some(txid) = served_by else {
            return self.not_yet(config);
        };
        // Written down first: once the mark is there, nothing may keep this answer from being sent.
        let serve = written(&VerifyAnswer::Serve {
            txid: txid::wire(&txid).ok_or(Stop::Failed("txid"))?,
            network: loaded.invoice.network,
        })?;
        if !serve_once(tx, loaded.id, now_i64)? {
            return written(&VerifyAnswer::AlreadyServed);
        }
        Ok(serve)
    }

    /// Puts what was read into the payments of the invoice, as a step of the watcher does. Only a step
    /// closes an invoice.
    fn apply(
        &self,
        tx: &Transaction<'_>,
        params: &ChainParams,
        read: &Read,
    ) -> Result<Applied, Stop> {
        let nonce = &self.loaded.invoice.nonce;
        // A place that the wallet does not agree with is no answer, as for the watcher.
        let agreed = |reading: &Reading| -> Result<bool, DbError> {
            let agrees = agrees(tx, &reading.txid, reading.place)?;
            if !agrees {
                not_read("other place");
            }
            Ok(agrees)
        };
        let mut stored = Vec::new();
        for reading in &read.stored {
            if agreed(reading)? {
                stored.push(reading.clone());
            }
        }
        let named = match &read.named {
            Some(reading) if agreed(reading)? => Some(reading),
            _ => None,
        };
        let (covered, since, asked) = (read.covered, self.since, self.stored.len());
        let every = |asked, readings: &[Reading]| {
            invoice::every_payment_is_read(tx, self.loaded.id, since, asked, readings)
        };
        // Without all of the others nothing moves up, and what the proof names waits as well.
        let all = named.map(|named| [&stored[..], std::slice::from_ref(named)].concat());
        let all = match all {
            Some(all) if every(asked + 1, &all)? => Some(all),
            _ => None,
        };
        if let Some(all) = all {
            match invoice::apply_open(tx, params, nonce, covered, since, &all) {
                // As if it had not been named.
                Err(ApplyError::Check(_)) => {}
                applied => return Ok(applied?),
            }
        }
        Ok(apply_known(
            tx,
            params,
            nonce,
            covered,
            since,
            every(asked, &stored)?,
            &stored,
        )?)
    }

    fn not_yet<S, C, W>(&self, config: &Config<S, C, W>) -> Result<Vec<u8>, Stop> {
        not_yet(config, &self.loaded.invoice)
    }
}

fn not_yet<S, C, W>(config: &Config<S, C, W>, invoice: &Invoice) -> Result<Vec<u8>, Stop> {
    let now_ms = (config.clock)();
    let offer = answer(&config.params, invoice.clone(), now_ms)?;
    written(&VerifyAnswer::NotYet {
        challenge: offer.challenge,
        closes_at_ms: offer.closes_at_ms,
        server_time_ms: offer.server_time_ms,
    })
}

const NO_ANSWER: &str = "no answer in time";

/// `cause` is a text of this program's own.
fn not_read(cause: &'static str) {
    tracing::warn!(cause, "a transaction was not read for a call");
}

const fn cause_of(error: &ReadError) -> &'static str {
    match error {
        ReadError::Source(SourceError::Deadline) => NO_ANSWER,
        ReadError::Source(SourceError::TooMuch) => "answer too large",
        ReadError::Source(SourceError::Answer(_)) => "answer not possible",
        ReadError::Source(SourceError::Unavailable | SourceError::Tls(_) | SourceError::Url) => {
            "source unavailable"
        }
        ReadError::Bytes(_) => "other bytes",
        ReadError::NoKey => "no viewing key",
        ReadError::Wallet(_) => "wallet",
    }
}

impl From<ApplyError> for Stop {
    fn from(error: ApplyError) -> Self {
        match error {
            ApplyError::Db(error) => error.into(),
            ApplyError::NoInvoice => Self::Failed("invoice"),
            ApplyError::Check(_) => Self::Failed("payments"),
        }
    }
}
