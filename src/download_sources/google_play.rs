use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use futures_util::StreamExt;
use gpapi::error::ErrorKind as GpapiErrorKind;
use gpapi::Gpapi;
use indicatif::MultiProgress;
use tokio::time::{sleep, Duration as TokioDuration};

use crate::util::progress_bar::progress_wrapper;

pub async fn download_apps(
    apps: Vec<(String, Option<String>)>,
    parallel: usize,
    sleep_duration: u64,
    email: &str,
    aas_token: Option<&str>,
    auth_token: Option<&str>,
    outpath: &Path,
    accept_tos: bool,
    mut options: HashMap<&str, &str>,
) {
    let device = options.remove("device").unwrap_or("px_9a");
    let split_apk = match options.remove("split_apk") {
        Some(val) if val == "1" || val.to_lowercase() == "true" => true,
        _ => false,
    };
    let include_additional_files = match options.remove("include_additional_files") {
        Some(val) if val == "1" || val.to_lowercase() == "true" => true,
        _ => false,
    };
    let include_dex_metadata = match options.remove("include_dex_metadata") {
        Some(val) if val == "1" || val.to_lowercase() == "true" => true,
        _ => false,
    };
    let mut gpa = match options.remove("device_properties_file") {
        None => Gpapi::new(device, email),
        Some(file) => Gpapi::from_device_properties_file(device, email, file)
    };
    if let Some(locale) = options.remove("locale") {
        gpa.set_locale(locale);
    }
    if let Some(timezone) = options.remove("timezone") {
        gpa.set_timezone(timezone);
    }

    // Set the appropriate token type
    if let Some(aas) = aas_token {
        gpa.set_aas_token(aas);
    } else if let Some(auth) = auth_token {
        gpa.set_auth_token(auth);
    } else {
        eprintln!("Either AAS token or AUTH token must be provided");
        std::process::exit(1);
    }
    if let Err(err) = gpa.login().await {
        match err.kind() {
            GpapiErrorKind::TermsOfService => {
                if accept_tos {
                    match gpa.accept_tos().await {
                        Ok(_) => {
                            println!("Google Play Terms of Service accepted.");
                        },
                        Err(e) => {
                            eprintln!("Could not accept Google Play Terms of Service: {}", e);
                            std::process::exit(1);
                        },
                    }
                } else {
                    println!("{}\nPlease read the ToS here: https://play.google.com/about/play-terms/index.html\nIf you accept, please pass the --accept-tos flag.", err);
                    std::process::exit(1);
                }
            },
            _ => {
                eprintln!("Could not log in to Google Play.  Please check your credentials and try again later. {}", err);
                std::process::exit(1);
            }
        }
    }

    let mp = Rc::new(MultiProgress::new());
    let gpa = Rc::new(gpa);
    futures_util::stream::iter(
        apps.into_iter().map(|app| {
            let (app_id, app_version) = app;
            let gpa = Rc::clone(&gpa);
            let mp_dl1 = Rc::clone(&mp);
            let mp_dl2 = Rc::clone(&mp);
            let mp_dl3 = Rc::clone(&mp);
            let mp_log = Rc::clone(&mp);

            async move {
                if let Ok(version_code) = app_version.as_deref().map(|v| parse_version_code(v).ok_or(())).transpose() {
                    let app_string = match version_code {
                        Some(version_code) => format!("{}@{}", app_id, version_code),
                        None => app_id.clone(),
                    };
                    mp_log.suspend(|| println!("Downloading {} from Google Play...", app_string));
                    if sleep_duration > 0 {
                        sleep(TokioDuration::from_millis(sleep_duration)).await;
                    }
                    match gpa.download(&app_id, version_code, split_apk, include_dex_metadata, include_additional_files, Path::new(outpath), Some(&progress_wrapper(mp_dl1))).await {
                        Ok(_) => mp_log.suspend(|| println!("{} downloaded successfully!", app_string)),
                        Err(err) if matches!(err.kind(), GpapiErrorKind::FileExists) => {
                            mp_log.println(format!("File already exists for {}. Skipping...", app_id)).unwrap();
                        }
                        Err(err) if matches!(err.kind(), GpapiErrorKind::DirectoryExists) => {
                            mp_log.println(format!("Split APK directory already exists for {}. Skipping...", app_id)).unwrap();
                        }
                        Err(err) if matches!(err.kind(), GpapiErrorKind::InvalidApp) => {
                            mp_log.println(format!("Invalid app response for {}. Skipping...", app_string)).unwrap();
                        }
                        Err(err) if matches!(err.kind(), GpapiErrorKind::PermissionDenied) => {
                            mp_log.println(format!("Permission denied when attempting to write file for {}. Skipping...", app_string)).unwrap();
                        }
                        Err(_) => {
                            mp_log.println(format!("An error has occurred attempting to download {}.  Retry #1...", app_string)).unwrap();
                            match gpa.download(&app_id, version_code, split_apk, include_dex_metadata, include_additional_files, Path::new(outpath), Some(&progress_wrapper(mp_dl2))).await {
                                Ok(_) => mp_log.suspend(|| println!("{} downloaded successfully!", app_string)),
                                Err(_) => {
                                    mp_log.println(format!("An error has occurred attempting to download {}.  Retry #2...", app_string)).unwrap();
                                    match gpa.download(&app_id, version_code, split_apk, include_dex_metadata, include_additional_files, Path::new(outpath), Some(&progress_wrapper(mp_dl3))).await {
                                        Ok(_) => mp_log.suspend(|| println!("{} downloaded successfully!", app_string)),
                                        Err(_) => {
                                            mp_log.println(format!("An error has occurred attempting to download {}. Skipping...", app_string)).unwrap();
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    mp_log.println(format!("Google Play versions must be numeric version codes ({}@{}). Skipping...", app_id, app_version.unwrap())).unwrap();
                }
            }
        })
    ).buffer_unordered(parallel).collect::<Vec<()>>().await;
}

/// Parse a Google Play version code, which must be a positive integer
fn parse_version_code(version: &str) -> Option<i64> {
    version.trim().parse::<i64>().ok().filter(|version_code| *version_code > 0)
}

pub async fn request_aas_token(
    email: &str,
    oauth_token: &str,
    mut options: HashMap<&str, &str>,
) {
    let device = options.remove("device").unwrap_or("px_9a");
    let mut api = match options.remove("device_properties_file") {
        None => Gpapi::new(device, email),
        Some(file) => Gpapi::from_device_properties_file(device, email, file)
    };
    match api.request_aas_token(oauth_token).await {
        Ok(()) => {
            let aas_token = api.get_aas_token().unwrap();
            eprintln!("AAS Token:");
            println!("{}", aas_token);
        },
        Err(_) => {
            println!("Error: was not able to retrieve AAS token with the provided OAuth token. Please provide new OAuth token and try again.");
        }
    }
}

pub fn list_versions(apps: Vec<(String, Option<String>)>) {
    for app in apps {
        let (app_id, _) = app;
        println!("Versions available for {} on Google Play:", app_id);
        println!("| Google Play does not list the versions it has available.");
        println!("| To download a specific version, pass its version code: {}@<version_code>", app_id);
    }
}
