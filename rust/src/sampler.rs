//! Live adapter sampling. Native replacement for `sampler.ps1` + `sampler.js`:
//! reads the active interface's octet counters via IP Helper (`GetIfTable2`)
//! once a second and smooths with the same EMA (0.45 old / 0.55 new).

/// One interface's counters at one instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Counters {
    pub index: u32,
    pub rx: u64,
    pub tx: u64,
}

/// EMA smoother — exact port of the `handleLine` logic in sampler.js.
#[derive(Debug, Default, Clone)]
pub struct RateSmoother {
    last: Option<(i64, u64, u64)>,
    ema_down: Option<f64>,
    ema_up: Option<f64>,
}

impl RateSmoother {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget the baseline (pause/resume, adapter switch).
    pub fn reset(&mut self) {
        self.last = None;
        self.ema_down = None;
        self.ema_up = None;
    }

    /// Feed one sample. Returns smoothed (down, up) in bytes/second.
    pub fn push(&mut self, ms: i64, rx: u64, tx: u64) -> Option<(f64, f64)> {
        let mut out = None;
        if let Some((last_ms, last_rx, last_tx)) = self.last {
            let seconds = (ms - last_ms) as f64 / 1000.0;
            if seconds > 0.2 {
                let reset = rx < last_rx || tx < last_tx;
                let down = if reset { 0.0 } else { (rx - last_rx) as f64 / seconds };
                let up = if reset { 0.0 } else { (tx - last_tx) as f64 / seconds };
                self.ema_down = Some(match self.ema_down {
                    None => down,
                    Some(e) => e * 0.45 + down * 0.55,
                });
                self.ema_up = Some(match self.ema_up {
                    None => up,
                    Some(e) => e * 0.45 + up * 0.55,
                });
                out = Some((
                    self.ema_down.unwrap().max(0.0),
                    self.ema_up.unwrap().max(0.0),
                ));
            }
        }
        self.last = Some((ms, rx, tx));
        out
    }
}

#[cfg(target_os = "windows")]
pub use win_impl::read_active_counters;
#[cfg(target_os = "windows")]
mod win_impl {
    use super::Counters;
    use windows::Win32::NetworkManagement::IpHelper::*;
    use windows::Win32::Networking::WinSock::ADDRESS_FAMILY;

    const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
    const IF_TYPE_TUNNEL: u32 = 131;
    const IF_OPER_STATUS_UP: u32 = 1;

    #[derive(Debug, Clone)]
    struct IfRow {
        index: u32,
        if_type: u32,
        oper_status: u32,
        hardware: bool,
        link_speed: u64,
        rx: u64,
        tx: u64,
    }

    fn if_table() -> Vec<IfRow> {
        unsafe {
            // GetIfTable2 allocates the table; FreeMibTable releases it.
            let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
            if GetIfTable2(&mut table).0 != 0 || table.is_null() {
                return Vec::new();
            }
            let count = (*table).NumEntries as usize;
            let rows = std::ptr::addr_of!((*table).Table) as *const MIB_IF_ROW2;
            let mut out = Vec::with_capacity(count);
            for i in 0..count {
                let row = &*rows.add(i);
                out.push(IfRow {
                    index: row.InterfaceIndex,
                    if_type: row.Type,
                    oper_status: row.OperStatus.0 as u32,
                    // MIB_IF_ROW2_0 bitfield: bit 0 is HardwareInterface.
                    hardware: row.InterfaceAndOperStatusFlags._bitfield & 0x01 != 0,
                    link_speed: row.ReceiveLinkSpeed.max(row.TransmitLinkSpeed),
                    rx: row.InOctets,
                    tx: row.OutOctets,
                });
            }
            FreeMibTable(table as *mut _);
            out
        }
    }

    /// Interfaces that own a default route (0.0.0.0/0 or ::/0), lowest metric first.
    fn default_route_ifaces() -> Vec<u32> {
        unsafe {
            let mut table: *mut MIB_IPFORWARD_TABLE2 = std::ptr::null_mut();
            // AF_UNSPEC (0): both IPv4 and IPv6 default routes.
            if GetIpForwardTable2(ADDRESS_FAMILY(0), &mut table).0 != 0 || table.is_null() {
                return Vec::new();
            }
            let count = (*table).NumEntries as usize;
            let rows = std::ptr::addr_of!((*table).Table) as *const MIB_IPFORWARD_ROW2;
            let mut routes: Vec<(u32, u32)> = Vec::new(); // (metric, iface)
            for i in 0..count {
                let row = &*rows.add(i);
                // A /0 destination prefix is a default route; its address is
                // by definition all-zero (0.0.0.0/0 or ::/0).
                if row.DestinationPrefix.PrefixLength == 0 {
                    routes.push((row.Metric, row.InterfaceIndex));
                }
            }
            FreeMibTable(table as *mut _);
            routes.sort_by_key(|r| r.0);
            routes.into_iter().map(|r| r.1).collect()
        }
    }

    /// Pick the adapter that carries traffic — port of `Get-ActiveAdapter`
    /// in sampler.ps1: default-gateway interface first (fastest on ties),
    /// then the fastest physical interface that is up.
    pub fn read_active_counters() -> Option<Counters> {
        let rows = if_table();
        let candidates: Vec<&IfRow> = rows
            .iter()
            .filter(|r| {
                r.oper_status == IF_OPER_STATUS_UP
                    && r.if_type != IF_TYPE_SOFTWARE_LOOPBACK
                    && r.if_type != IF_TYPE_TUNNEL
            })
            .collect();
        if candidates.is_empty() {
            return None;
        }
        let gateway = default_route_ifaces();
        let pick = candidates
            .iter()
            .filter(|r| gateway.contains(&r.index))
            .max_by_key(|r| r.link_speed)
            .copied()
            .or_else(|| {
                candidates
                    .iter()
                    .filter(|r| r.hardware)
                    .max_by_key(|r| r.link_speed)
                    .copied()
            })
            .or_else(|| candidates.iter().max_by_key(|r| r.link_speed).copied())?;
        Some(Counters {
            index: pick.index,
            rx: pick.rx,
            tx: pick.tx,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sample_only_sets_baseline() {
        let mut s = RateSmoother::new();
        assert_eq!(s.push(1_000, 1_000_000, 500_000), None);
        let (d, u) = s.push(2_000, 1_100_000, 510_000).unwrap();
        assert_eq!(d, 100_000.0);
        assert_eq!(u, 10_000.0);
    }

    #[test]
    fn ema_blends_045_055() {
        let mut s = RateSmoother::new();
        s.push(0, 0, 0);
        let (d1, _) = s.push(1_000, 100_000, 0).unwrap();
        assert_eq!(d1, 100_000.0);
        // next interval only 50k B/s -> 100k*0.45 + 50k*0.55 = 72_500
        let (d2, _) = s.push(2_000, 150_000, 0).unwrap();
        assert_eq!(d2, 72_500.0);
    }

    #[test]
    fn counter_reset_yields_zero_not_negative() {
        let mut s = RateSmoother::new();
        s.push(0, 1_000_000, 1_000_000);
        s.push(1_000, 1_100_000, 1_100_000);
        let (d, u) = s.push(2_000, 5, 5).unwrap(); // counters wrapped/reset
        assert!(d < 100_000.0 && u < 100_000.0, "({d},{u})");
        assert!(d >= 0.0 && u >= 0.0);
    }

    #[test]
    fn sub_200ms_samples_ignored_for_rate() {
        let mut s = RateSmoother::new();
        s.push(0, 0, 0);
        assert_eq!(s.push(100, 50_000, 0), None);
        assert!(s.push(1_100, 150_000, 0).is_some());
    }

    #[test]
    fn reset_clears_state() {
        let mut s = RateSmoother::new();
        s.push(0, 0, 0);
        s.push(1_000, 100_000, 0);
        s.reset();
        assert_eq!(s.push(2_000, 200_000, 0), None);
    }
}
