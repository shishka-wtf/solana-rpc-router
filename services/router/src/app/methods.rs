use crate::app::types::{Backend, Hook, Route};
use std::collections::BTreeMap;

pub const CLOUDBREAK: &[&str] = &[
    "getAccountInfo",
    "getMultipleAccounts",
    "getBalance",
    "getProgramAccounts",
    "getTokenAccountsByOwner",
    "getTokenAccountsByDelegate",
    "getTokenAccountBalance",
    "getTokenSupply",
    "getGenesisHash",
    "getVersion",
    "getSlot",
    "getHealth",
    "getSupply",
    "getLargestAccounts",
    "getTokenLargestAccounts",
    "getVoteAccounts",
    "getTokenAccountsByMint",
];

pub const SUPERBANK: &[&str] = &[
    "getTransaction",
    "getSignaturesForAddress",
    "getSignatureStatuses",
    "getBlock",
    "getBlocks",
    "getBlocksWithLimit",
    "getBlockHeight",
    "getBlockTime",
    "getTransactionCount",
    "getLatestBlockhash",
    "isBlockhashValid",
    "getFirstAvailableBlock",
    "minimumLedgerSlot",
    "getInflationReward",
    "getEpochSchedule",
    "getTransactionsForAddress",
];

pub const AGAVE: &[&str] = &[
    "sendTransaction",
    "simulateTransaction",
    "requestAirdrop",
    "getFeeForMessage",
    "getRecentPrioritizationFees",
    "getClusterNodes",
    "getLeaderSchedule",
    "getSlotLeader",
    "getSlotLeaders",
    "getIdentity",
    "getEpochInfo",
    "getInflationGovernor",
    "getInflationRate",
    "getBlockCommitment",
    "getBlockProduction",
    "getRecentPerformanceSamples",
    "getHighestSnapshotSlot",
    "getMaxRetransmitSlot",
    "getMaxShredInsertSlot",
    "getMinimumBalanceForRentExemption",
    "getStakeMinimumDelegation",
    "getAgGenesisCert",
    "getVatActiveSetRankMap",
];

pub const HOOKS: &[(&str, Hook)] = &[
    ("getBlock", Hook::Block),
    ("getTransaction", Hook::Transaction),
];

pub fn routes(overrides: &BTreeMap<String, Backend>, head: bool) -> BTreeMap<String, Route> {
    let defaults = [
        (Backend::Cloudbreak, CLOUDBREAK),
        (Backend::Superbank, SUPERBANK),
        (Backend::Agave, AGAVE),
    ];
    let mut routes = BTreeMap::new();
    for (backend, methods) in defaults {
        for method in methods {
            routes.insert(
                method.to_string(),
                Route {
                    backend,
                    hook: Hook::None,
                    label: 0,
                },
            );
        }
    }
    for (method, backend) in overrides {
        routes.insert(
            method.clone(),
            Route {
                backend: *backend,
                hook: Hook::None,
                label: 0,
            },
        );
    }
    for (method, hook) in HOOKS {
        if let Some(route) = routes.get_mut(*method).filter(|_| head) {
            route.hook = *hook;
        }
    }
    routes
}
