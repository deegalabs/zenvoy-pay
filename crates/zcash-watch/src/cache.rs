//! The blocks of one sync, held in memory between their download and their scan.
//!
//! Nothing of it is kept: a sync that is cut short downloads its blocks again.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Mutex, MutexGuard, PoisonError};

use zcash_client_backend::data_api::chain::{error::Error as ChainError, BlockCache, BlockSource};
use zcash_client_backend::data_api::scanning::ScanRange;
use zcash_client_backend::proto::compact_formats::CompactBlock;
use zcash_protocol::consensus::BlockHeight;

#[derive(Default)]
pub(crate) struct MemoryCache(Mutex<BTreeMap<u32, CompactBlock>>);

/// The future of a method of the library's cache trait, as the trait declares it.
type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, Infallible>> + Send + 'a>>;

impl MemoryCache {
    fn blocks(&self) -> MutexGuard<'_, BTreeMap<u32, CompactBlock>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn bounds(range: &ScanRange) -> std::ops::Range<u32> {
    u32::from(range.block_range().start)..u32::from(range.block_range().end)
}

impl BlockSource for MemoryCache {
    type Error = Infallible;

    fn with_blocks<F, WalletErrT>(
        &self,
        from_height: Option<BlockHeight>,
        limit: Option<usize>,
        mut with_block: F,
    ) -> Result<(), ChainError<WalletErrT, Self::Error>>
    where
        F: FnMut(CompactBlock) -> Result<(), ChainError<WalletErrT, Self::Error>>,
    {
        let start = from_height.map_or(0, u32::from);
        let blocks: Vec<CompactBlock> = self
            .blocks()
            .range(start..)
            .take(limit.unwrap_or(usize::MAX))
            .map(|(_, block)| block.clone())
            .collect();
        blocks.into_iter().try_for_each(&mut with_block)
    }
}

impl BlockCache for MemoryCache {
    fn get_tip_height(&self, range: Option<&ScanRange>) -> Result<Option<BlockHeight>, Infallible> {
        let blocks = self.blocks();
        let tip = match range {
            Some(range) => blocks.range(bounds(range)).next_back().map(|(h, _)| *h),
            None => blocks.keys().next_back().copied(),
        };
        Ok(tip.map(BlockHeight::from_u32))
    }

    fn read<'a, 'b, 'c>(&'a self, range: &'b ScanRange) -> Answer<'c, Vec<CompactBlock>>
    where
        'a: 'c,
        'b: 'c,
        Self: 'c,
    {
        let read = self
            .blocks()
            .range(bounds(range))
            .map(|(_, block)| block.clone())
            .collect();
        Box::pin(async move { Ok(read) })
    }

    fn insert<'a, 'c>(&'a self, compact_blocks: Vec<CompactBlock>) -> Answer<'c, ()>
    where
        'a: 'c,
        Self: 'c,
    {
        let mut blocks = self.blocks();
        for block in compact_blocks {
            // A height outside 32 bits is no block of this chain; the scan then misses it and stops.
            if let Ok(height) = u32::try_from(block.height) {
                blocks.insert(height, block);
            }
        }
        drop(blocks);
        Box::pin(async move { Ok(()) })
    }

    fn delete<'a, 'c>(&'a self, range: ScanRange) -> Answer<'c, ()>
    where
        'a: 'c,
        Self: 'c,
    {
        let mut blocks = self.blocks();
        for height in bounds(&range) {
            blocks.remove(&height);
        }
        drop(blocks);
        Box::pin(async move { Ok(()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zcash_client_backend::data_api::scanning::ScanPriority;

    fn block(height: u64) -> CompactBlock {
        CompactBlock {
            height,
            ..Default::default()
        }
    }

    fn range(start: u32, end: u32) -> ScanRange {
        ScanRange::from_parts(
            BlockHeight::from_u32(start)..BlockHeight::from_u32(end),
            ScanPriority::Historic,
        )
    }

    #[tokio::test]
    async fn blocks_are_kept_by_height_until_they_are_deleted() {
        let cache = MemoryCache::default();
        assert_eq!(cache.get_tip_height(None), Ok(None));
        cache
            .insert(vec![block(12), block(10), block(11), block(1 << 32)])
            .await
            .unwrap();
        assert_eq!(
            cache.get_tip_height(None),
            Ok(Some(BlockHeight::from_u32(12)))
        );
        assert_eq!(
            cache.get_tip_height(Some(&range(10, 12))),
            Ok(Some(BlockHeight::from_u32(11)))
        );
        let heights =
            |blocks: Vec<CompactBlock>| blocks.iter().map(|b| b.height).collect::<Vec<_>>();
        assert_eq!(heights(cache.read(&range(10, 12)).await.unwrap()), [10, 11]);

        let mut seen = Vec::new();
        cache
            .with_blocks::<_, Infallible>(Some(BlockHeight::from_u32(11)), Some(5), |block| {
                seen.push(block.height);
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, [11, 12]);

        cache.delete(range(10, 12)).await.unwrap();
        assert_eq!(heights(cache.read(&range(0, 100)).await.unwrap()), [12]);
    }
}
