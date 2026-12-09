#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_uses_counter_deltas_without_double_counting_guest() {
        let before = cpu_ticks("cpu 100 10 20 200 10 0 0 0 30 2\n").unwrap();
        let after = cpu_ticks("cpu 130 10 30 250 20 0 0 0 60 2\n").unwrap();
        assert_eq!(cpu_usage(before, after), Some(40.0));
        assert_eq!(cpu_usage(after, before), None);
        assert_eq!(cpu_usage(after, after), None);
    }

    #[test]
    fn memory_counts_reclaimable_memory_as_available() {
        assert_eq!(memory("MemTotal: 1000 kB\nMemFree: 100 kB\nMemAvailable: 750 kB"), Some((256000, 1024000)));
        assert_eq!(memory("MemTotal: 1000 kB"), None);
    }

    #[test]
    fn network_ignores_loopback() {
        let input = "lo: 100 0 0 0 0 0 0 0 200\n eth0: 300 0 0 0 0 0 0 0 500";
        assert_eq!(network(input), Some((300, 500)));
    }
}

use std::{fs, process::Command, time::{Instant, SystemTime, UNIX_EPOCH}};

#[derive(Default)]
pub struct Collector {
    cpu: Option<(u64, u64)>,
    network: Option<((u64, u64), Instant)>,
}

impl Collector {
    pub fn sample(&mut self) -> String {
        let now = Instant::now();
        let current_cpu = fs::read_to_string("/proc/stat").ok().and_then(|text| cpu_ticks(&text));
        let cpu = self.cpu.zip(current_cpu).and_then(|(before, after)| cpu_usage(before, after));
        self.cpu = current_cpu;

        let current_net = fs::read_to_string("/proc/net/dev").ok().and_then(|text| network(&text));
        let rates = self.network.zip(current_net).and_then(|(((old_rx, old_tx), time), (rx, tx))| {
            let seconds = now.duration_since(time).as_secs_f64();
            if seconds <= 0.0 {
                return None;
            }
            Some((rx.checked_sub(old_rx)? as f64 / seconds, tx.checked_sub(old_tx)? as f64 / seconds))
        });
        self.network = current_net.map(|counts| (counts, now));

        let mem = fs::read_to_string("/proc/meminfo").ok().and_then(|text| memory(&text));
        let disk = disk();
        let uptime = fs::read_to_string("/proc/uptime").ok().and_then(|text| {
            text.split_whitespace().next()?.parse::<f64>().ok().filter(|value| value.is_finite())
        });
        let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        format!(
            r#"{{"time":{},"cpu":{},"memUsed":{},"memTotal":{},"diskUsed":{},"diskTotal":{},"rx":{},"tx":{},"uptime":{}}}"#,
            timestamp, json_number(cpu),
            json_number(mem.map(|value| value.0)), json_number(mem.map(|value| value.1)),
            json_number(disk.map(|value| value.0)), json_number(disk.map(|value| value.1)),
            json_number(rates.map(|value| value.0)), json_number(rates.map(|value| value.1)),
            json_number(uptime),
        )
    }
}

fn json_number(value: Option<impl ToString>) -> String {
    value.map_or_else(|| "null".into(), |number| number.to_string())
}

fn cpu_ticks(text: &str) -> Option<(u64, u64)> {
    let mut fields = text.lines().next()?.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    let mut ticks = [0_u64; 8];
    for (index, field) in fields.take(ticks.len()).enumerate() {
        ticks[index] = field.parse().ok()?;
    }
    let idle = ticks[3].checked_add(ticks[4])?;
    let total = ticks.into_iter().try_fold(0_u64, u64::checked_add)?;
    (total > 0).then_some((total, idle))
}

fn cpu_usage(before: (u64, u64), after: (u64, u64)) -> Option<f64> {
    let total = after.0.checked_sub(before.0)?;
    let idle = after.1.checked_sub(before.1)?;
    let busy = total.checked_sub(idle)?;
    (total > 0).then(|| 100.0 * busy as f64 / total as f64)
}

fn memory(text: &str) -> Option<(u64, u64)> {
    let kib = |key: &str| -> Option<u64> {
        text.lines().find_map(|line| line.strip_prefix(key))?
            .split_whitespace().next()?.parse().ok()
    };
    let total = kib("MemTotal:")?;
    let available = kib("MemAvailable:")?;
    Some((total.checked_sub(available)?.checked_mul(1024)?, total.checked_mul(1024)?))
}

fn network(text: &str) -> Option<(u64, u64)> {
    let (mut rx, mut tx) = (0_u64, 0_u64);
    for (name, fields) in text.lines().filter_map(|line| line.split_once(':')) {
        if name.trim() == "lo" {
            continue;
        }
        let mut fields = fields.split_whitespace();
        rx = rx.checked_add(fields.next()?.parse().ok()?)?;
        tx = tx.checked_add(fields.nth(7)?.parse().ok()?)?;
    }
    Some((rx, tx))
}

fn disk() -> Option<(u64, u64)> {
    let output = Command::new("/usr/bin/df").args(["-Pk", "/"]).env("LC_ALL", "C").output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?;
    let mut fields = text.lines().nth(1)?.split_whitespace().skip(1);
    let total = fields.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
    let used = fields.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
    Some((used, total))
}
