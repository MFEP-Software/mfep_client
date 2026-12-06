use crate::modules::ModuleManager;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use sysinfo::{Pid, System};

#[derive(Deserialize)]
pub struct KernelRequest {
    pub action: String,
    #[serde(default)]
    pub payload: Value,
}

#[derive(Serialize)]
pub struct KernelResponse {
    pub status: String,
    pub source: String,
    pub data: Value,
}

pub struct Kernel {
    pub module_manager: ModuleManager,
    pub sys: System,
    pub modules_dir: String,
    pub cache_dir: String,
    pub data_dir: String,
    pub config_path: String,
    pub config: Value,
    pub target_os: String,
    pub ready: bool,
    pub ui_pid: Option<u32>,
}

impl Kernel {
    pub fn new(
        modules_dir: &str,
        cache_dir: &str,
        data_dir: &str,
        config_path: &str,
        target_os: &str,
    ) -> Self {
        let mut sys = System::new_all().unwrap();
        sys.refresh_all();
        let config = Self::load_or_init_config(config_path);

        Self {
            module_manager: ModuleManager::new(cache_dir, data_dir, config.clone()),
            sys,
            modules_dir: modules_dir.to_string(),
            cache_dir: cache_dir.to_string(),
            data_dir: data_dir.to_string(),
            config_path: config_path.to_string(),
            config,
            target_os: target_os.to_string(),
            ready: false,
            ui_pid: None,
        }
    }

    fn active_modules(&self) -> Vec<Value> {
        let mut active = self.module_manager.list_active();
        active.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
        active
    }

    fn load_or_init_config(config_path: &str) -> Value {
        let p = Path::new(config_path);
        if p.exists() {
            if let Ok(raw) = fs::read_to_string(p) {
                if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
                    return parsed;
                }
            }
        }

        let default_cfg = json!({
            "kernel": {
                "host": "127.0.0.1",
                "port": 19090,
                "worker_threads": 1,
                "default_policy": {
                    "max_ram_mb": 32.0,
                    "max_cpu_percent": 15.0,
                    "max_threads": 1,
                    "max_bandwidth_kbps": 1024
                }
            },
            "modules": {
                "wifi": {
                    "enabled": true,
                    "bind_ip": "127.0.0.1",
                    "local_port": 502,
                    "max_ram_mb": 24.0,
                    "max_cpu_percent": 15.0,
                    "max_threads": 1,
                    "max_bandwidth_kbps": 2048
                },
                "usb": {
                    "enabled": true,
                    "bind_ip": "127.0.0.1",
                    "local_port": 503,
                    "max_ram_mb": 24.0,
                    "max_cpu_percent": 15.0,
                    "max_threads": 1
                },
                "serial": {
                    "enabled": true,
                    "bind_ip": "127.0.0.1",
                    "local_port": 504,
                    "max_ram_mb": 16.0,
                    "max_cpu_percent": 10.0,
                    "max_threads": 1
                },
                "files": {
                    "enabled": true,
                    "bind_ip": "127.0.0.1",
                    "local_port": 505,
                    "max_ram_mb": 24.0,
                    "max_cpu_percent": 15.0,
                    "max_threads": 1
                },
                "connector": {
                    "enabled": true,
                    "bind_ip": "127.0.0.1",
                    "local_port": 506,
                    "max_ram_mb": 16.0,
                    "max_cpu_percent": 10.0,
                    "max_threads": 1
                },
                "net_diag": {
                    "enabled": true,
                    "bind_ip": "127.0.0.1",
                    "local_port": 507,
                    "max_ram_mb": 16.0,
                    "max_cpu_percent": 10.0,
                    "max_threads": 1
                }
            }
        });

        if let Some(parent) = p.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(p, serde_json::to_string_pretty(&default_cfg).unwrap());
        default_cfg
    }

    fn save_config(&self) {
        let _ = fs::write(
            &self.config_path,
            serde_json::to_string_pretty(&self.config).unwrap(),
        );
    }

    pub async fn boot_and_verify(&mut self) -> Vec<(String, bool, String)> {
        let results = self
            .module_manager
            .boot_and_verify_all(&self.modules_dir)
            .await;
        self.ready = results.iter().all(|(_, ok, _)| *ok);
        results
    }

    pub async fn handle_request(&mut self, req: KernelRequest) -> (KernelResponse, bool) {
        match req.action.as_str() {
            "kernel_ready" => (
                KernelResponse {
                    status: "ok".into(),
                    source: "kernel".into(),
                    data: json!({
                        "backend_ready": self.ready,
                        "os": self.target_os,
                        "cache_dir": self.cache_dir,
                        "data_dir": self.data_dir,
                        "config_path": self.config_path,
                        "active_mods": self.active_modules()
                    }),
                },
                false,
            ),

            "kernel_get_config" => (
                KernelResponse {
                    status: "ok".into(),
                    source: "kernel:config".into(),
                    data: self.config.clone(),
                },
                false,
            ),

            "kernel_update_config" => {
                let target = req.payload["module"].as_str().unwrap_or("");
                if target.is_empty() {
                    return (
                        KernelResponse {
                            status: "error".into(),
                            source: "kernel:config".into(),
                            data: json!({ "error": "Missing 'module' field" }),
                        },
                        false,
                    );
                }

                if self.config["modules"][target].is_null() {
                    self.config["modules"][target] = json!({});
                }

                if let Some(obj) = req.payload["settings"].as_object() {
                    for (k, v) in obj {
                        self.config["modules"][target][k] = v.clone();
                    }
                }

                self.save_config();
                self.module_manager.update_config(self.config.clone());

                let reboot_res = self.module_manager.reboot_module(target).await;
                (
                    KernelResponse {
                        status: "ok".into(),
                        source: "kernel:config".into(),
                        data: json!({
                            "module": target,
                            "updated_config": self.config["modules"][target],
                            "reboot": reboot_res
                        }),
                    },
                    false,
                )
            }

            "kernel_set_limits" => {
                let target = req.payload["module"].as_str().unwrap_or("");
                if target.is_empty() {
                    return (
                        KernelResponse {
                            status: "error".into(),
                            source: "kernel".into(),
                            data: json!({"error": "Missing 'module' field"}),
                        },
                        false,
                    );
                }

                let mut policy = self
                    .module_manager
                    .policies
                    .get(target)
                    .cloned()
                    .unwrap_or_default();

                if let Some(ram) = req.payload["max_ram_mb"].as_f64() {
                    policy.max_ram_mb = Some(ram);
                    self.config["modules"][target]["max_ram_mb"] = json!(ram);
                }
                if let Some(cpu) = req.payload["max_cpu_percent"].as_f64() {
                    policy.max_cpu_percent = Some(cpu as f32);
                    self.config["modules"][target]["max_cpu_percent"] = json!(cpu);
                }
                if let Some(threads) = req.payload["max_threads"].as_u64() {
                    policy.max_threads = Some(threads as usize);
                    self.config["modules"][target]["max_threads"] = json!(threads);
                }
                if let Some(bw) = req.payload["max_bandwidth_kbps"].as_u64() {
                    policy.max_bandwidth_kbps = Some(bw);
                    self.config["modules"][target]["max_bandwidth_kbps"] = json!(bw);
                }
                if let Some(port) = req.payload["local_port"].as_u64() {
                    self.config["modules"][target]["local_port"] = json!(port);
                }

                self.save_config();
                self.module_manager.update_config(self.config.clone());
                self.module_manager
                    .policies
                    .insert(target.to_string(), policy.clone());

                let reboot_res = self.module_manager.reboot_module(target).await;

                (
                    KernelResponse {
                        status: "ok".into(),
                        source: "kernel:config".into(),
                        data: json!({
                            "module": target,
                            "applied_policy": policy,
                            "reboot": reboot_res
                        }),
                    },
                    false,
                )
            }

            "kernel_reboot_mod" => {
                let target = req.payload["module"].as_str().unwrap_or("");
                if target.is_empty() {
                    return (
                        KernelResponse {
                            status: "error".into(),
                            source: "kernel".into(),
                            data: json!({ "error": "Missing 'module' field" }),
                        },
                        false,
                    );
                }
                match self.module_manager.reboot_module(target).await {
                    Ok(info) => (
                        KernelResponse {
                            status: "ok".into(),
                            source: "kernel:reboot".into(),
                            data: info,
                        },
                        false,
                    ),
                    Err(e) => (
                        KernelResponse {
                            status: "error".into(),
                            source: "kernel:reboot".into(),
                            data: json!({ "error": e }),
                        },
                        false,
                    ),
                }
            }

            "kernel_stats" => {
                let stats = self.collect_telemetry();
                (
                    KernelResponse {
                        status: "ok".into(),
                        source: "kernel:monitor".into(),
                        data: stats,
                    },
                    false,
                )
            }

            "kernel_modules" => (
                KernelResponse {
                    status: "ok".into(),
                    source: "kernel".into(),
                    data: json!({
                        "backend_ready": self.ready,
                        "modules": self.active_modules()
                    }),
                },
                false,
            ),

            "kernel_mod_catalog" => {
                let mut modules = self.module_manager.catalog(&self.modules_dir);
                let listed = modules
                    .iter()
                    .filter_map(|item| item["name"].as_str().map(str::to_string))
                    .collect::<HashSet<_>>();
                for active in self.active_modules() {
                    let Some(name) = active["name"].as_str() else { continue };
                    if listed.contains(name) { continue; }
                    modules.push(json!({
                        "name": name,
                        "kind": "built-in",
                        "language": "Built-in",
                        "extension": "",
                        "toolchain_available": true,
                        "size_bytes": 0,
                        "enabled": true,
                        "disabled_marker": false,
                        "running": true,
                        "builtin": true,
                        "metadata": {"name": name, "version": "", "author": "MFEP", "description": "Built-in module"},
                        "deps": {},
                        "runtime": active
                    }));
                }
                modules.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
                (KernelResponse {
                    status: "ok".into(),
                    source: "kernel".into(),
                    data: json!({"modules": modules}),
                }, false)
            }

            "kernel_mod_toggle" => {
                let target = req.payload["module"].as_str().unwrap_or("");
                let Some(enabled) = req.payload["enabled"].as_bool() else {
                    return (
                        KernelResponse {
                            status: "error".into(),
                            source: "kernel".into(),
                            data: json!({ "error": "Missing boolean 'enabled' field" }),
                        },
                        false,
                    );
                };
                if target.is_empty() {
                    return (
                        KernelResponse {
                            status: "error".into(),
                            source: "kernel".into(),
                            data: json!({ "error": "Missing 'module' field" }),
                        },
                        false,
                    );
                }
                let old_value = self.config["modules"][target]["enabled"].clone();
                self.config["modules"][target]["enabled"] = json!(enabled);
                self.module_manager.update_config(self.config.clone());
                match self
                    .module_manager
                    .toggle_module(&self.modules_dir, target, enabled)
                    .await
                {
                    Ok(result) => {
                        self.save_config();
                        self.ready = result["verification"].as_array().is_some_and(|items| {
                            items.iter().all(|item| item[1].as_bool() == Some(true))
                        });
                        (
                            KernelResponse {
                                status: "ok".into(),
                                source: "kernel".into(),
                                data: result,
                            },
                            false,
                        )
                    }
                    Err(error) => {
                        if old_value.is_null() {
                            self.config["modules"][target]
                                .as_object_mut()
                                .map(|cfg| cfg.remove("enabled"));
                        } else {
                            self.config["modules"][target]["enabled"] = old_value;
                        }
                        self.module_manager.update_config(self.config.clone());
                        (
                            KernelResponse {
                                status: "error".into(),
                                source: "kernel".into(),
                                data: json!({ "error": error }),
                            },
                            false,
                        )
                    }
                }
            }

            "kernel_reload" => {
                self.config = Self::load_or_init_config(&self.config_path);
                self.module_manager.update_config(self.config.clone());
                self.module_manager.shutdown_all().await;
                let res = self.boot_and_verify().await;
                (
                    KernelResponse {
                        status: "ok".into(),
                        source: "kernel".into(),
                        data: json!({ "backend_ready": self.ready, "verification": res }),
                    },
                    false,
                )
            }

            "kernel_shutdown" => {
                self.module_manager.shutdown_all().await;
                (
                    KernelResponse {
                        status: "ok".into(),
                        source: "kernel".into(),
                        data: json!({ "msg": "Shutdown complete" }),
                    },
                    true,
                )
            }

            addon_name => match self.module_manager.dispatch(addon_name, &req.payload).await {
                Ok(data) => (
                    KernelResponse {
                        status: "ok".into(),
                        source: format!("addon:{}", addon_name),
                        data,
                    },
                    false,
                ),
                Err(err) => (
                    KernelResponse {
                        status: "error".into(),
                        source: "kernel".into(),
                        data: json!({ "error": err }),
                    },
                    false,
                ),
            },
        }
    }

    fn collect_telemetry(&mut self) -> Value {
        self.sys.refresh_all();

        let mut module_metrics = json!({});
        let mut warnings = vec![];
        let mut application_pids = HashSet::new();
        application_pids.insert(std::process::id());
        if let Some(pid) = self.ui_pid {
            application_pids.insert(pid);
        }

        for (name, proc_arc) in &self.module_manager.modules {
            let mut metrics = json!({
                "kind": "module",
                "pid": null,
                "local_port": null,
                "cpu_percent": null,
                "ram_mb": null,
                "threads_limit": null,
                "bandwidth_limit_kbps": null,
            });
            if let Ok(proc_info) = proc_arc.try_lock() {
                application_pids.insert(proc_info.pid);
                metrics["pid"] = json!(proc_info.pid);
                metrics["local_port"] = json!(proc_info.local_port);
                metrics["threads_limit"] = json!(proc_info.policy.max_threads);
                metrics["bandwidth_limit_kbps"] = json!(proc_info.policy.max_bandwidth_kbps);

                let pid = Pid::from_u32(proc_info.pid);
                if let Some(process) = self.sys.process(pid) {
                    let ram_mb = process.memory() as f64 / 1024.0 / 1024.0;
                    if let Some(max_ram) = proc_info.policy.max_ram_mb {
                        if ram_mb > max_ram {
                            warnings.push(format!(
                                "{}: RAM Limit ({:.1}MB > {:.1}MB)",
                                name, ram_mb, max_ram
                            ));
                        }
                    }

                    metrics["cpu_percent"] = json!(process.cpu_usage());
                    metrics["ram_mb"] = json!((ram_mb * 100.0).round() / 100.0);
                }
            }
            module_metrics[name] = metrics;
        }

        let mut application_cpu_percent = 0.0_f32;
        let mut application_memory_bytes = 0_u64;
        let mut application_processes = 0;
        for raw_pid in application_pids {
            if let Some(process) = self.sys.process(Pid::from_u32(raw_pid)) {
                application_cpu_percent += process.cpu_usage();
                application_memory_bytes += process.memory();
                application_processes += 1;
            }
        }

        json!({
            "system": {
                "os": self.target_os
            },
            "client": {
                "cpu_percent": (application_cpu_percent * 10.0).round() / 10.0,
                "ram_mb": ((application_memory_bytes as f64 / 1024.0 / 1024.0) * 100.0).round() / 100.0,
                "processes": application_processes
            },
            "modules": module_metrics,
            "policy_warnings": warnings
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Kernel;
    use std::fs;

    #[test]
    fn telemetry_reports_application_usage_without_host_totals() {
        let root = std::env::temp_dir().join(format!("mfep-telemetry-test-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let config_path = root.join("config.json");
        let mut kernel = Kernel::new(
            "",
            root.to_str().unwrap(),
            root.to_str().unwrap(),
            config_path.to_str().unwrap(),
            "test",
        );

        let telemetry = kernel.collect_telemetry();
        let client = telemetry["client"].as_object().unwrap();
        assert!(client["cpu_percent"].is_number());
        assert!(client["ram_mb"].is_number());
        assert!(client["processes"].as_u64().unwrap() >= 1);
        assert!(telemetry["system"]["global_cpu_percent"].is_null());
        assert!(telemetry["system"]["total_ram_mb"].is_null());
        fs::remove_dir_all(root).unwrap();
    }
}
