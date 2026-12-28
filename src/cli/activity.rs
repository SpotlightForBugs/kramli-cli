use super::*;

const MAX_ACTIVITY_PAGES: usize = 1000;

pub(super) struct ActivityArgs {
    pub(super) list_id: i64,
    pub(super) limit: u32,
    pub(super) before: Option<i64>,
    pub(super) all: bool,
}

fn validate_activity_args(args: &ActivityArgs) -> Result<(), String> {
    if args.limit == 0 {
        return Err(tr_args(
            "mcp-argument-positive",
            &[("name", "limit".to_string())],
        ));
    }
    if args.before.is_some_and(|before| before <= 0) {
        return Err(tr_args(
            "mcp-argument-positive",
            &[("name", "before".to_string())],
        ));
    }
    Ok(())
}

fn activity_query(args: &ActivityArgs, cursor: Option<i64>) -> Vec<(String, String)> {
    let mut query = vec![
        ("limit".to_string(), args.limit.to_string()),
        ("envelope".to_string(), "1".to_string()),
    ];
    if let Some(before) = cursor.or(args.before) {
        query.push(("before".to_string(), before.to_string()));
    }
    query
}

pub(super) fn activity_dry_run_request(args: ActivityArgs) -> Result<DryRunRequest, String> {
    validate_activity_args(&args)?;
    let query = activity_query(&args, None);
    let borrowed: Vec<(&str, &str)> = query
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    Ok(dry_run_request(
        "GET",
        dry_run_query_path(&format!("/api/lists/{}/activity", args.list_id), &borrowed),
        None,
    ))
}

fn activity_data_and_cursor(payload: Value) -> Result<(Vec<ActivityEntry>, Option<i64>), String> {
    match payload {
        Value::Array(_) => {
            let entries = serde_json::from_value(payload).map_err(|error| {
                tr_args(
                    "api-parse-response-error",
                    &[
                        ("error", error.to_string()),
                        ("body", "activity".to_string()),
                    ],
                )
            })?;
            Ok((entries, None))
        }
        Value::Object(_) => {
            let data = payload.get("data").cloned().ok_or_else(|| {
                tr_args(
                    "api-parse-response-error",
                    &[
                        ("error", "missing data".to_string()),
                        ("body", "activity".to_string()),
                    ],
                )
            })?;
            let entries = serde_json::from_value(data).map_err(|error| {
                tr_args(
                    "api-parse-response-error",
                    &[
                        ("error", error.to_string()),
                        ("body", "activity".to_string()),
                    ],
                )
            })?;
            let next_cursor = payload
                .get("page_info")
                .and_then(|page_info| page_info.get("next_cursor"))
                .filter(|cursor| !cursor.is_null())
                .map(|cursor| {
                    cursor
                        .as_i64()
                        .filter(|cursor| *cursor > 0)
                        .ok_or_else(|| tr("mcp-argument-invalid"))
                })
                .transpose()?;
            Ok((entries, next_cursor))
        }
        _ => Err(tr_args(
            "api-parse-response-error",
            &[
                ("error", "expected an array or envelope".to_string()),
                ("body", "activity".to_string()),
            ],
        )),
    }
}

async fn fetch_activity_page(
    api: &ApiClient,
    args: &ActivityArgs,
    cursor: Option<i64>,
) -> Result<(Vec<ActivityEntry>, Option<i64>), String> {
    let query = activity_query(args, cursor);
    let borrowed: Vec<(&str, &str)> = query
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let payload: Value = api
        .get_query(&format!("/lists/{}/activity", args.list_id), &borrowed)
        .await?;
    activity_data_and_cursor(payload)
}

async fn fetch_activity_pages<Fetch, Future>(mut fetch: Fetch) -> Result<Vec<ActivityEntry>, String>
where
    Fetch: FnMut(Option<i64>) -> Future,
    Future: std::future::Future<Output = Result<(Vec<ActivityEntry>, Option<i64>), String>>,
{
    let (mut entries, mut cursor) = fetch(None).await?;
    let mut pages = 1_usize;
    while let Some(next_cursor) = cursor {
        if pages >= MAX_ACTIVITY_PAGES {
            return Err(tr_args(
                "cli-activity-page-limit",
                &[("pages", MAX_ACTIVITY_PAGES.to_string())],
            ));
        }
        let (next_entries, following_cursor) = fetch(Some(next_cursor)).await?;
        entries.extend(next_entries);
        if following_cursor == Some(next_cursor) {
            return Err(tr_args(
                "cli-activity-page-limit",
                &[("pages", pages.to_string())],
            ));
        }
        cursor = following_cursor;
        pages += 1;
    }
    Ok(entries)
}

pub(super) async fn run_activity(args: ActivityArgs, as_json: bool) -> Result<(), String> {
    validate_activity_args(&args)?;
    let api = get_api()?;
    let entries = if args.all {
        fetch_activity_pages(|cursor| fetch_activity_page(&api, &args, cursor)).await?
    } else {
        fetch_activity_page(&api, &args, None).await?.0
    };
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&entries).unwrap_or_default()
        );
    } else {
        output::print_activity(&entries);
    }
    if !as_json {
        let details = entries
            .iter()
            .map(|entry| output::activity_detail_text(entry.detail.as_ref()))
            .collect::<Vec<_>>();
        print_link_previews_for_texts(&api, details.iter().map(String::as_str)).await;
    }
    maybe_auto_handoff(&api, args.list_id, None, as_json).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn server_with_base_url(
        responses: Vec<String>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test server should bind");
        let base_url = format!("http://{}", listener.local_addr().expect("addr"));
        let ready = (!responses.is_empty())
            .then(|| crate::test_env::register_mock_server(base_url.clone()));
        let handle = tokio::spawn(async move {
            if let Some(ready) = ready {
                let _ = ready.await;
            }
            let mut requests = Vec::new();
            for body in responses {
                let (mut stream, _) =
                    tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept())
                        .await
                        .expect("test server accept timed out")
                        .expect("request should connect");
                let mut buffer = [0_u8; 4096];
                let read = tokio::io::AsyncReadExt::read(&mut stream, &mut buffer)
                    .await
                    .expect("request should read");
                requests.push(
                    String::from_utf8_lossy(&buffer[..read])
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                );
                let header = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                tokio::io::AsyncWriteExt::write_all(&mut stream, header.as_bytes())
                    .await
                    .expect("response header should write");
                tokio::io::AsyncWriteExt::write_all(&mut stream, body.as_bytes())
                    .await
                    .expect("response body should write");
            }
            requests
        });
        (base_url, handle)
    }

    #[kramli_test_macros::tokio_test]
    async fn envelope_returns_only_data_and_follows_cursors() {
        let responses = vec![
            json!({
                "data": [{"id": 30, "detail": {"text": "newest"}}],
                "page_info": {"limit": 1, "count": 1, "next_cursor": 29, "truncated": true}
            })
            .to_string(),
            json!({
                "data": [{"id": 29, "detail": {"text": "older"}}],
                "page_info": {"limit": 1, "count": 1, "next_cursor": null, "truncated": false}
            })
            .to_string(),
        ];
        let (base_url, requests) = server_with_base_url(responses).await;
        crate::test_env::with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
                ("KRAMLI_AUTO_HANDOFF", "false"),
            ],
            || async {
                run_activity(
                    ActivityArgs {
                        list_id: 7,
                        limit: 1,
                        before: Some(31),
                        all: true,
                    },
                    true,
                )
                .await
                .expect("all should aggregate cursor pages");
            },
        )
        .await;
        let requests = requests.await.expect("server should finish");
        assert_eq!(requests.len(), 2);
        let first = reqwest::Url::parse(&format!(
            "http://localhost{}",
            requests[0].split_whitespace().nth(1).expect("request path")
        ))
        .expect("first request URL");
        let second = reqwest::Url::parse(&format!(
            "http://localhost{}",
            requests[1].split_whitespace().nth(1).expect("request path")
        ))
        .expect("second request URL");
        assert_eq!(first.path(), "/api/lists/7/activity");
        assert_eq!(second.path(), "/api/lists/7/activity");
        let params = |url: &reqwest::Url| {
            url.query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            params(&first),
            vec![
                ("limit".to_string(), "1".to_string()),
                ("envelope".to_string(), "1".to_string()),
                ("before".to_string(), "31".to_string()),
            ]
        );
        assert_eq!(params(&second)[2], ("before".to_string(), "29".to_string()));
    }

    #[kramli_test_macros::tokio_test]
    async fn legacy_array_remains_a_single_page_without_cursor_pagination() {
        let (base_url, requests) = server_with_base_url(vec![
            json!([{"id": 8, "detail": {"text": "legacy"}}]).to_string(),
        ])
        .await;
        crate::test_env::with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
                ("KRAMLI_AUTO_HANDOFF", "false"),
            ],
            || async {
                run_activity(
                    ActivityArgs {
                        list_id: 7,
                        limit: 20,
                        before: None,
                        all: false,
                    },
                    true,
                )
                .await
                .expect("legacy array should render");
            },
        )
        .await;
        let requests = requests.await.expect("server should finish");
        assert_eq!(requests.len(), 1);
        let path = requests[0].split_whitespace().nth(1).expect("request path");
        let url = reqwest::Url::parse(&format!("http://localhost{path}")).expect("URL");
        assert_eq!(url.path(), "/api/lists/7/activity");
        let params: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(params.get("limit").map(String::as_str), Some("20"));
        assert_eq!(params.get("envelope").map(String::as_str), Some("1"));
    }

    #[kramli_test_macros::tokio_test]
    async fn legacy_array_with_all_stops_without_a_cursor() {
        let (base_url, requests) = server_with_base_url(vec![json!([]).to_string()]).await;
        crate::test_env::with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
                ("KRAMLI_AUTO_HANDOFF", "false"),
            ],
            || async {
                run_activity(
                    ActivityArgs {
                        list_id: 7,
                        limit: 20,
                        before: None,
                        all: true,
                    },
                    true,
                )
                .await
                .expect("legacy array should not loop");
            },
        )
        .await;
        assert_eq!(requests.await.expect("server should finish").len(), 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn non_advancing_cursor_returns_an_error_instead_of_looping() {
        let page = json!({
            "data": [],
            "page_info": {"next_cursor": 4, "truncated": true}
        })
        .to_string();
        let (base_url, requests) = server_with_base_url(vec![page.clone(), page]).await;
        let result = crate::test_env::with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                run_activity(
                    ActivityArgs {
                        list_id: 7,
                        limit: 20,
                        before: None,
                        all: true,
                    },
                    true,
                )
                .await
            },
        )
        .await;
        assert_eq!(
            result,
            Err(tr_args(
                "cli-activity-page-limit",
                &[("pages", "1".to_string())]
            ))
        );
        assert_eq!(requests.await.expect("server should finish").len(), 2);
    }

    #[kramli_test_macros::tokio_test]
    async fn dry_run_previews_only_the_initial_page_even_with_all() {
        let args = ActivityArgs {
            list_id: 7,
            limit: 25,
            before: Some(41),
            all: true,
        };
        let preview = activity_dry_run_request(args).expect("activity preview should build");
        assert_eq!(preview.method, "GET");
        assert_eq!(
            preview.path,
            "/api/lists/7/activity?limit=25&envelope=1&before=41"
        );
        assert!(preview.body.is_none());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let base_url = format!("http://{}", listener.local_addr().expect("addr"));
        crate::test_env::with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
            ],
            || async {
                run_command_with_context(
                    Commands::Activity {
                        list_id: 7,
                        limit: 25,
                        before: Some(41),
                        all: true,
                    },
                    CommandContext {
                        as_json: true,
                        dry_run: true,
                    },
                )
                .await
                .expect("activity dry-run should preview");
            },
        )
        .await;
        let accepted =
            tokio::time::timeout(std::time::Duration::from_millis(250), listener.accept()).await;
        assert!(accepted.is_err(), "activity preview must not connect");
    }

    #[kramli_test_macros::test]
    fn clap_rejects_zero_limits_and_non_positive_cursors() {
        for args in [
            vec!["kramli", "activity", "7", "--limit", "0"],
            vec!["kramli", "activity", "7", "--before", "0"],
            vec!["kramli", "activity", "7", "--before", "-2"],
        ] {
            assert!(Cli::try_parse_from(&args).is_err(), "{args:?}");
        }
        assert!(Cli::try_parse_from(["kramli", "activity", "7", "--all"]).is_ok());
    }

    #[kramli_test_macros::tokio_test]
    async fn malformed_activity_payloads_and_cursors_return_parse_errors() {
        for (payload, expected) in [
            (json!([{"id": "not an integer"}]), "activity"),
            (json!({}), "missing data"),
            (json!({"data": [{"id": "not an integer"}]}), "activity"),
            (json!(null), "expected an array or envelope"),
        ] {
            let error = activity_data_and_cursor(payload).expect_err("invalid activity data");
            assert!(
                error.contains(expected),
                "{error} should contain {expected}"
            );
        }
        for cursor in [json!("invalid"), json!(0), json!(-1)] {
            let payload = json!({"data": [], "page_info": {"next_cursor": cursor}});
            assert_eq!(
                activity_data_and_cursor(payload).unwrap_err(),
                tr("mcp-argument-invalid")
            );
        }
    }

    #[kramli_test_macros::tokio_test]
    async fn activity_validation_rejects_non_positive_cursor_before_requests() {
        let args = ActivityArgs {
            list_id: 7,
            limit: 20,
            before: Some(0),
            all: false,
        };
        assert_eq!(
            activity_dry_run_request(args).unwrap_err(),
            tr_args("mcp-argument-positive", &[("name", "before".to_string())])
        );
        let args = ActivityArgs {
            list_id: 7,
            limit: 20,
            before: Some(-2),
            all: false,
        };
        assert!(run_activity(args, true).await.is_err());
    }

    #[kramli_test_macros::tokio_test]
    async fn human_activity_output_uses_the_same_api_without_handoff() {
        let (base_url, requests) = server_with_base_url(vec![
            json!([{"id": 8, "detail": {"text": "No links here"}}]).to_string(),
        ])
        .await;
        crate::test_env::with_env_vars_async(
            &[
                ("KRAMLI_URL", base_url.as_str()),
                ("KRAMLI_API_KEY", "kramli_test"),
                ("KRAMLI_AUTO_HANDOFF", "false"),
            ],
            || async {
                run_activity(
                    ActivityArgs {
                        list_id: 7,
                        limit: 20,
                        before: None,
                        all: false,
                    },
                    false,
                )
                .await
                .expect("human activity should render");
            },
        )
        .await;
        assert_eq!(requests.await.expect("server should finish").len(), 1);
    }

    #[kramli_test_macros::tokio_test]
    async fn page_cap_reports_incomplete_history_after_one_thousand_pages() {
        let pages = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted_pages = pages.clone();
        let result = fetch_activity_pages(move |_| {
            let page = counted_pages.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            async move { Ok((Vec::new(), Some(page as i64))) }
        })
        .await;
        assert_eq!(pages.load(std::sync::atomic::Ordering::SeqCst), 1000);
        assert_eq!(
            result.err(),
            Some(tr_args(
                "cli-activity-page-limit",
                &[("pages", MAX_ACTIVITY_PAGES.to_string())]
            ))
        );
    }

    #[kramli_test_macros::test]
    fn invalid_pagination_is_rejected_even_when_constructed_programmatically() {
        let args = ActivityArgs {
            list_id: 7,
            limit: 0,
            before: None,
            all: false,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let result = runtime.block_on(run_activity(args, true));
        assert_eq!(
            result,
            Err(tr_args(
                "mcp-argument-positive",
                &[("name", "limit".to_string())]
            ))
        );
    }
}
