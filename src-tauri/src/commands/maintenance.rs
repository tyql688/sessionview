//! One maintenance writer per app. A reload can replace the HTTP client while
//! its index pass is still running. Overlapping callers can use that pass's
//! result, but a later request must scan for new files again.

use tokio::sync::{Mutex, watch};

use crate::models::PricingCatalogStatus;

#[derive(Default)]
pub(crate) struct Maintenance {
    active: Mutex<Option<watch::Receiver<Option<IndexUpdate>>>>,
}

pub(super) struct IndexUpdate {
    pub indexed: usize,
    pub pricing: Option<PricingCatalogStatus>,
}

/// The worker owns the only sender. Dropping it releases the slot even if
/// the request disconnects, the task panics, or the operation fails.
pub(super) struct MaintenanceGuard(watch::Sender<Option<IndexUpdate>>);

impl MaintenanceGuard {
    pub fn finish(self, update: IndexUpdate) {
        self.0.send_replace(Some(update));
    }
}

pub(super) enum Start<T> {
    Run(MaintenanceGuard),
    Joined(T),
}

impl Maintenance {
    async fn begin(&self) -> Result<MaintenanceGuard, watch::Receiver<Option<IndexUpdate>>> {
        let mut active = self.active.lock().await;
        if let Some(receiver) = active.as_ref()
            && receiver.has_changed().is_ok()
        {
            return Err(receiver.clone());
        }
        let (sender, receiver) = watch::channel(None);
        *active = Some(receiver);
        Ok(MaintenanceGuard(sender))
    }

    pub(super) async fn try_acquire(&self) -> Option<MaintenanceGuard> {
        self.begin().await.ok()
    }

    pub(super) async fn start_or_join<T>(
        &self,
        select: impl Fn(&IndexUpdate) -> Option<T>,
    ) -> Start<T> {
        loop {
            let mut running = match self.begin().await {
                Ok(guard) => return Start::Run(guard),
                Err(running) => running,
            };
            if running.changed().await.is_ok()
                && let Some(value) = running.borrow().as_ref().and_then(&select)
            {
                return Start::Joined(value);
            }
            // A provider-only scan or a failed pass cannot satisfy a full scan.
        }
    }
}

#[cfg(test)]
mod tests {
    use std::pin::{Pin, pin};
    use std::task::{Context, Waker};

    use super::*;

    // Poll once to put each caller behind the active writer without sleeps.
    fn waiting(future: Pin<&mut impl Future>) {
        assert!(
            future
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }

    #[test]
    fn concurrent_pricing_and_index_requests_share_only_the_running_pass() {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let maintenance = Maintenance::default();
                let writer = maintenance.try_acquire().await.unwrap();
                let mut scan = pin!(maintenance.start_or_join(|p| Some(p.indexed)));
                let mut prices = pin!(maintenance.start_or_join(|p| p.pricing.clone()));
                waiting(scan.as_mut());
                waiting(prices.as_mut());
                assert!(maintenance.try_acquire().await.is_none());
                writer.finish(IndexUpdate {
                    indexed: 7,
                    pricing: Some(PricingCatalogStatus {
                        updated_at: Some("2026-01-01T00:00:00Z".into()),
                        model_count: 3,
                        needs_refresh: false,
                    }),
                });
                assert!(matches!(scan.await, Start::Joined(7)));
                assert!(matches!(prices.await, Start::Joined(status) if status.model_count == 3));
                assert!(matches!(
                    maintenance.start_or_join(|p| Some(p.indexed)).await,
                    Start::Run(_)
                ));
            });
    }

    #[test]
    fn unrelated_or_interrupted_passes_release_waiters_without_claiming_success() {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let maintenance = Maintenance::default();
                let writer = maintenance.try_acquire().await.unwrap();
                let mut scan = pin!(maintenance.start_or_join(|p| Some(p.indexed)));
                waiting(scan.as_mut());
                drop(writer);
                let Start::Run(next) = scan.await else {
                    panic!("an incomplete pass cannot satisfy an index request");
                };
                let mut prices = pin!(maintenance.start_or_join(|p| p.pricing.clone()));
                waiting(prices.as_mut());
                next.finish(IndexUpdate {
                    indexed: 0,
                    pricing: None,
                });
                assert!(matches!(prices.await, Start::Run(_)));
            });
    }
}
