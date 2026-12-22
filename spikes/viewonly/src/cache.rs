//! In-memory compact block cache for `zcash_client_backend::sync::run`.

use std::{
    collections::BTreeMap,
    convert::Infallible,
    sync::{Arc, Mutex, MutexGuard},
};

use async_trait::async_trait;
use zcash_client_backend::{
    data_api::{
        chain::{error as chain_error, BlockCache, BlockSource},
        scanning::ScanRange,
    },
    proto::compact_formats::CompactBlock,
};
use zcash_protocol::consensus::BlockHeight;

#[derive(Clone, Default)]
pub struct MemCache(Arc<Mutex<BTreeMap<u32, CompactBlock>>>);

impl MemCache {
    fn guard(&self) -> MutexGuard<'_, BTreeMap<u32, CompactBlock>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn bounds(range: &ScanRange) -> std::ops::Range<u32> {
    u32::from(range.block_range().start)..u32::from(range.block_range().end)
}

impl BlockSource for MemCache {
    type Error = Infallible;

    fn with_blocks<F, WalletErrT>(
        &self,
        from_height: Option<BlockHeight>,
        limit: Option<usize>,
        mut with_block: F,
    ) -> Result<(), chain_error::Error<WalletErrT, Self::Error>>
    where
        F: FnMut(CompactBlock) -> Result<(), chain_error::Error<WalletErrT, Self::Error>>,
    {
        let start = from_height.map_or(0, u32::from);
        let blocks: Vec<_> = self
            .guard()
            .range(start..)
            .take(limit.unwrap_or(usize::MAX))
            .map(|(_, b)| b.clone())
            .collect();
        blocks.into_iter().try_for_each(&mut with_block)
    }
}

#[async_trait]
impl BlockCache for MemCache {
    fn get_tip_height(
        &self,
        range: Option<&ScanRange>,
    ) -> Result<Option<BlockHeight>, Self::Error> {
        let g = self.guard();
        let tip = match range {
            Some(r) => g.range(bounds(r)).next_back().map(|(h, _)| *h),
            None => g.keys().next_back().copied(),
        };
        Ok(tip.map(BlockHeight::from_u32))
    }

    async fn read(&self, range: &ScanRange) -> Result<Vec<CompactBlock>, Self::Error> {
        Ok(self
            .guard()
            .range(bounds(range))
            .map(|(_, b)| b.clone())
            .collect())
    }

    async fn insert(&self, blocks: Vec<CompactBlock>) -> Result<(), Self::Error> {
        let mut g = self.guard();
        for b in blocks {
            if let Ok(h) = u32::try_from(b.height) {
                g.insert(h, b);
            }
        }
        Ok(())
    }

    async fn delete(&self, range: ScanRange) -> Result<(), Self::Error> {
        let gone = bounds(&range);
        self.guard().retain(|h, _| !gone.contains(h));
        Ok(())
    }
}
