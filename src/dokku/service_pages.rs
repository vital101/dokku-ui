use crate::domain::command::DokkuCommand;
use crate::domain::parse::{parse_app_links, parse_logs, parse_service_list};
use crate::domain::service_name::ServiceName;
use crate::domain::service_plugin::{ServicePlugin, ServicePluginGeneration};
use crate::domain::types::{LogLines, ServiceInfo};

use super::client::{DokkuClient, DokkuError};

/// Lists a plugin's services with a live `<plugin>:info` fetch per service so
/// the list page can show status/version. Only the `<plugin>:list` failure
/// propagates (the caller renders a retry card); an unreadable service degrades
/// to [`ServiceInfo::unknown`].
pub async fn plugin_services(
    client: &dyn DokkuClient,
    plugin: ServicePlugin,
    generation: ServicePluginGeneration,
) -> Result<Vec<ServiceInfo>, DokkuError> {
    let output = client.exec(&DokkuCommand::ServiceList { plugin }).await?;
    let names = parse_service_list(&output.stdout);

    let mut services = Vec::with_capacity(names.len());
    for name in names {
        let info = match super::app_pages::service_info(client, plugin.as_str(), &name, generation)
            .await
        {
            Ok(Some(info)) => info,
            _ => ServiceInfo::unknown(plugin.as_str(), name),
        };
        services.push(info);
    }
    Ok(services)
}

/// `<plugin>:list` -> bare service names, no `<plugin>:info` fetch per service.
/// Used by the app wizard's services step, which only needs names (the plan is
/// executed later, so status/version columns would cost SSH for nothing).
pub async fn service_names(
    client: &dyn DokkuClient,
    plugin: ServicePlugin,
) -> Result<Vec<String>, DokkuError> {
    let output = client.exec(&DokkuCommand::ServiceList { plugin }).await?;
    Ok(parse_service_list(&output.stdout))
}

/// `<plugin>:links <service>` -> the apps the service is linked to.
pub async fn service_linked_apps(
    client: &dyn DokkuClient,
    plugin: ServicePlugin,
    service: &ServiceName,
) -> Result<Vec<String>, DokkuError> {
    let output = client
        .exec(&DokkuCommand::ServiceLinks {
            plugin,
            service: service.clone(),
        })
        .await?;
    Ok(parse_app_links(&output.stdout))
}

/// Fetches the service container's most recent log lines as a bounded
/// snapshot (`follow: false`). Live tailing goes through the SSE route, which
/// uses `follow: true`. The 2.x generation can only snapshot its 100-line
/// default, so the requested count truncates that snapshot rather than asking
/// for it (a `--tail=<n>` would follow).
pub async fn service_logs(
    client: &dyn DokkuClient,
    plugin: ServicePlugin,
    service: &ServiceName,
    num_lines: u32,
    generation: ServicePluginGeneration,
) -> Result<LogLines, DokkuError> {
    let output = client
        .exec(&DokkuCommand::ServiceLogs {
            plugin,
            service: service.clone(),
            num_lines,
            follow: false,
            generation,
        })
        .await?;
    Ok(parse_logs(&output.stdout).tail(num_lines as usize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dokku::{DokkuOutput, MockClient};

    const REDIS_LIST: &str = include_str!("../../tests/fixtures/redis_list.txt");
    const REDIS_INFO: &str = include_str!("../../tests/fixtures/redis_info.txt");
    const REDIS_LOGS: &str = include_str!("../../tests/fixtures/redis_logs.txt");

    fn redis() -> ServicePlugin {
        ServicePlugin::try_from("redis").expect("plugin")
    }

    #[tokio::test]
    async fn plugin_services_fetches_info_per_service() {
        let client = MockClient::new()
            .stub(
                DokkuCommand::ServiceList { plugin: redis() },
                Ok(DokkuOutput::ok(REDIS_LIST)),
            )
            .stub(
                DokkuCommand::ServiceInfo {
                    plugin: "redis".into(),
                    service: "candid".into(),
                    generation: ServicePluginGeneration::Bash,
                },
                Ok(DokkuOutput::ok(REDIS_INFO)),
            );

        let services = plugin_services(&client, redis(), ServicePluginGeneration::Bash)
            .await
            .expect("services");

        assert_eq!(services.len(), 1);
        assert_eq!(services[0].service, "candid");
        assert_eq!(services[0].plugin, "redis");
        assert_eq!(services[0].status, "running");
        assert_eq!(services[0].version, "redis:7.2.4");
        let masked = services[0].masked_dsn().expect("dsn parsed");
        assert!(
            !masked.contains("XXXXXX"),
            "the stored password is masked, not echoed: {masked}"
        );
        assert!(masked.contains('@'), "the DSN shape survives: {masked}");
    }

    #[tokio::test]
    async fn plugin_services_degrades_unreadable_info_to_unknown() {
        let client = MockClient::new()
            .stub(
                DokkuCommand::ServiceList { plugin: redis() },
                Ok(DokkuOutput::ok(REDIS_LIST)),
            )
            .stub(
                DokkuCommand::ServiceInfo {
                    plugin: "redis".into(),
                    service: "candid".into(),
                    generation: ServicePluginGeneration::Bash,
                },
                Err(DokkuError::Exit {
                    code: 1,
                    stderr: "boom".into(),
                }),
            );

        let services = plugin_services(&client, redis(), ServicePluginGeneration::Bash)
            .await
            .expect("services");

        assert_eq!(services.len(), 1);
        assert_eq!(services[0].status, "");
        assert_eq!(services[0].status_label(), "unknown");
    }

    #[tokio::test]
    async fn plugin_services_empty_list_is_empty() {
        let client = MockClient::new().stub(
            DokkuCommand::ServiceList { plugin: redis() },
            Ok(DokkuOutput::ok(" !     There are no Redis services\n")),
        );

        assert!(
            plugin_services(&client, redis(), ServicePluginGeneration::Bash)
                .await
                .expect("services")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn plugin_services_propagates_list_failure() {
        let client = MockClient::new().stub(
            DokkuCommand::ServiceList { plugin: redis() },
            Err(DokkuError::Exit {
                code: 1,
                stderr: "plugin not installed".into(),
            }),
        );

        assert!(
            plugin_services(&client, redis(), ServicePluginGeneration::Bash)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn service_names_lists_names_with_a_single_list_call() {
        let client = MockClient::new().stub(
            DokkuCommand::ServiceList { plugin: redis() },
            Ok(DokkuOutput::ok(REDIS_LIST)),
        );

        let names = service_names(&client, redis()).await.expect("names");

        assert_eq!(names, vec!["candid"]);
        assert_eq!(
            client.calls(),
            vec![DokkuCommand::ServiceList { plugin: redis() }],
            "no per-service info calls"
        );
    }

    #[tokio::test]
    async fn service_names_propagates_list_failure() {
        let client = MockClient::new().stub(
            DokkuCommand::ServiceList { plugin: redis() },
            Err(DokkuError::Exit {
                code: 1,
                stderr: "plugin not installed".into(),
            }),
        );

        assert!(service_names(&client, redis()).await.is_err());
    }

    #[tokio::test]
    async fn service_linked_apps_parses_names() {
        let service = ServiceName::try_from("candid").expect("service");
        let client = MockClient::new().stub(
            DokkuCommand::ServiceLinks {
                plugin: redis(),
                service: service.clone(),
            },
            Ok(DokkuOutput::ok("roboswarm-server\n")),
        );

        assert_eq!(
            service_linked_apps(&client, redis(), &service)
                .await
                .expect("links"),
            vec!["roboswarm-server"]
        );
    }

    #[tokio::test]
    async fn service_linked_apps_empty_output_means_no_links() {
        let service = ServiceName::try_from("candid").expect("service");
        let client = MockClient::new().stub(
            DokkuCommand::ServiceLinks {
                plugin: redis(),
                service: service.clone(),
            },
            Ok(DokkuOutput::ok("")),
        );

        assert!(
            service_linked_apps(&client, redis(), &service)
                .await
                .expect("links")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn service_logs_tails_to_the_requested_line_count() {
        let service = ServiceName::try_from("candid").expect("service");
        let client = MockClient::new().stub(
            DokkuCommand::ServiceLogs {
                plugin: redis(),
                service: service.clone(),
                num_lines: 2,
                follow: false,
                generation: ServicePluginGeneration::Bash,
            },
            Ok(DokkuOutput::ok(REDIS_LOGS)),
        );

        let logs = service_logs(&client, redis(), &service, 2, ServicePluginGeneration::Bash)
            .await
            .expect("logs");

        assert_eq!(logs.len(), 2);
        assert_eq!(
            logs.as_slice()[0],
            "1:M 29 Sep 2026 10:00:00.101 # Server initialized"
        );
        assert_eq!(
            logs.as_slice()[1],
            "1:M 29 Sep 2026 10:00:00.102 * Ready to accept connections tcp"
        );
    }

    #[tokio::test]
    async fn service_logs_strips_ansi() {
        let service = ServiceName::try_from("candid").expect("service");
        let client = MockClient::new().stub(
            DokkuCommand::ServiceLogs {
                plugin: redis(),
                service: service.clone(),
                num_lines: 10,
                follow: false,
                generation: ServicePluginGeneration::Bash,
            },
            Ok(DokkuOutput::ok("\u{1b}[32mready\u{1b}[0m\n")),
        );

        let logs = service_logs(
            &client,
            redis(),
            &service,
            10,
            ServicePluginGeneration::Bash,
        )
        .await
        .expect("logs");

        assert_eq!(logs.as_slice(), &["ready"]);
    }
}
