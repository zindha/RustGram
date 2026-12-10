use std::time::Duration;

use serde::{Deserialize, Serialize};
use native_host::Emitter;
use vaegram::raw::{base, functions};
use vaegram::storage::Storage;
use vaegram::types::User;

use super::{map_error, validate_password, ApiError, PendingLogin, SecretString, TelegramState};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TwoFactorStatus {
    pub enabled: bool,
    pub hint: Option<String>,
    pub has_recovery: bool,
    pub email_unconfirmed_pattern: Option<String>,
    pub pending_reset_date: Option<i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnableTwoFactorRequest {
    pub password: SecretString,
    pub hint: Option<String>,
    pub email: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeTwoFactorRequest {
    pub current_password: SecretString,
    pub new_password: SecretString,
    pub hint: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisableTwoFactorRequest {
    pub password: SecretString,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmTwoFactorEmailRequest {
    pub code: SecretString,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveSessionInfo {
    pub id: String,
    pub device_model: String,
    pub platform: String,
    pub system_version: String,
    pub application_name: String,
    pub application_version: String,
    pub location: String,
    pub ip_address: String,
    pub log_in_date: i64,
    pub last_active_date: i64,
    pub current: bool,
    pub password_pending: bool,
    pub unconfirmed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveSessionsInfo {
    pub inactive_session_ttl_days: i32,
    pub sessions: Vec<ActiveSessionInfo>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrLoginInfo {
    pub flow_id: String,
    pub url: String,
    pub svg: String,
    pub expires: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct QrLoginEvent {
    flow_id: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    svg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
}

fn validate_hint(hint: Option<&str>) -> Result<(), ApiError> {
    if hint.is_some_and(|hint| hint.len() > 255) {
        return Err(ApiError::new(
            "invalid_hint",
            "The two-step verification hint can contain at most 255 bytes.",
        ));
    }
    Ok(())
}

fn validate_email(email: Option<&str>) -> Result<(), ApiError> {
    if let Some(email) = email {
        if email.is_empty()
            || email.len() > 254
            || !email.contains('@')
            || email.chars().any(char::is_whitespace)
        {
            return Err(ApiError::new(
                "invalid_email",
                "Enter a valid recovery email address, or leave it blank.",
            ));
        }
    }
    Ok(())
}

pub(crate) fn qr_svg(data: &str) -> Result<String, ApiError> {
    let code = qrcodegen::QrCode::encode_text(data, qrcodegen::QrCodeEcc::Medium)
        .map_err(|_| ApiError::new("qr_error", "Could not render the Telegram login QR code."))?;
    let border = 4;
    let size = code.size() + border * 2;
    use std::fmt::Write as _;
    let mut path = String::with_capacity((code.size() * code.size()) as usize / 2);
    for y in 0..code.size() {
        for x in 0..code.size() {
            if code.get_module(x, y) {
                write!(&mut path, "M{} {}h1v1h-1z", x + border, y + border)
                    .expect("string formatting");
            }
        }
    }
    Ok(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {size} {size}\" shape-rendering=\"crispEdges\"><rect width=\"100%\" height=\"100%\" fill=\"#fff\"/><path fill=\"#000\" d=\"{path}\"/></svg>"
    ))
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}

fn emit_qr(app: &native_host::AppHandle, flow_id: &str, event: QrLoginEvent) {
    if let Err(error) = app.emit("telegram://login_qr", &event) {
        eprintln!("[telegram] QR login event delivery: {error}");
    }
    let _ = flow_id;
}

impl TelegramState {
    pub async fn get_two_factor_status(&self, account: &str) -> Result<TwoFactorStatus, ApiError> {
        let client = self.sync_client(account).await?;
        let base::account::Password::Password(password) = client
            .invoke(&functions::account::GetPassword {})
            .await
            .map_err(|error| map_error(&error))?;
        Ok(TwoFactorStatus {
            enabled: password.has_password,
            hint: password.hint.filter(|hint| !hint.is_empty()),
            has_recovery: password.has_recovery,
            email_unconfirmed_pattern: password
                .email_unconfirmed_pattern
                .filter(|pattern| !pattern.is_empty()),
            pending_reset_date: password.pending_reset_date,
        })
    }

    pub async fn enable_two_factor(
        &self,
        account: &str,
        request: EnableTwoFactorRequest,
    ) -> Result<TwoFactorStatus, ApiError> {
        validate_password(&request.password.0)?;
        validate_hint(request.hint.as_deref())?;
        validate_email(request.email.as_deref())?;
        let client = self.sync_client(account).await?;
        let mut builder = client.enable_cloud_password(request.password.0);
        if let Some(hint) = request.hint {
            builder = builder.hint(hint);
        }
        if let Some(email) = request.email {
            builder = builder.email(email);
        }
        builder.await.map_err(|error| map_error(&error))?;
        self.get_two_factor_status(account).await
    }

    pub async fn change_two_factor(
        &self,
        account: &str,
        request: ChangeTwoFactorRequest,
    ) -> Result<TwoFactorStatus, ApiError> {
        validate_password(&request.current_password.0)?;
        validate_password(&request.new_password.0)?;
        validate_hint(request.hint.as_deref())?;
        let client = self.sync_client(account).await?;
        let mut builder =
            client.change_cloud_password(request.current_password.0, request.new_password.0);
        if let Some(hint) = request.hint {
            builder = builder.hint(hint);
        }
        builder.await.map_err(|error| map_error(&error))?;
        self.get_two_factor_status(account).await
    }

    pub async fn disable_two_factor(
        &self,
        account: &str,
        request: DisableTwoFactorRequest,
    ) -> Result<TwoFactorStatus, ApiError> {
        validate_password(&request.password.0)?;
        let client = self.sync_client(account).await?;
        client
            .remove_cloud_password(&request.password.0)
            .await
            .map_err(|error| map_error(&error))?;
        self.get_two_factor_status(account).await
    }

    pub async fn confirm_two_factor_email(
        &self,
        account: &str,
        request: ConfirmTwoFactorEmailRequest,
    ) -> Result<TwoFactorStatus, ApiError> {
        if !(4..=8).contains(&request.code.0.len())
            || !request.code.0.bytes().all(|byte| byte.is_ascii_digit())
        {
            return Err(ApiError::new(
                "invalid_code",
                "Enter the numeric confirmation code sent to the recovery email.",
            ));
        }
        let client = self.sync_client(account).await?;
        client
            .confirm_password_email(&request.code.0)
            .await
            .map_err(|error| map_error(&error))?;
        self.get_two_factor_status(account).await
    }

    pub async fn list_active_sessions(
        &self,
        account: &str,
    ) -> Result<ActiveSessionsInfo, ApiError> {
        let client = self.sync_client(account).await?;
        let sessions = client
            .get_active_sessions()
            .await
            .map_err(|error| map_error(&error))?;
        Ok(ActiveSessionsInfo {
            inactive_session_ttl_days: sessions.inactive_session_ttl_days,
            sessions: sessions
                .active_sessions
                .into_iter()
                .map(|session| ActiveSessionInfo {
                    id: session.id.to_string(),
                    device_model: session.device_model,
                    platform: session.platform,
                    system_version: session.system_version,
                    application_name: session.application_name,
                    application_version: session.application_version,
                    location: session.location,
                    ip_address: session.ip_address,
                    log_in_date: session.log_in_date.into(),
                    last_active_date: session.last_active_date.into(),
                    current: session.is_current,
                    password_pending: session.is_password_pending,
                    unconfirmed: session.is_unconfirmed,
                })
                .collect(),
        })
    }

    pub async fn terminate_active_session(
        &self,
        account: &str,
        session_id: &str,
    ) -> Result<(), ApiError> {
        let id = session_id
            .parse::<i64>()
            .map_err(|_| ApiError::new("invalid_session", "Select a valid Telegram session."))?;
        let client = self.sync_client(account).await?;
        let sessions = client
            .get_active_sessions()
            .await
            .map_err(|error| map_error(&error))?;
        let session = sessions
            .active_sessions
            .iter()
            .find(|session| session.id == id)
            .ok_or_else(|| {
                ApiError::new(
                    "session_not_found",
                    "That session is no longer active. Refresh the session list.",
                )
            })?;
        if session.is_current {
            return Err(ApiError::new(
                "current_session",
                "Use Log out to end the current session.",
            ));
        }
        client
            .terminate_session(id)
            .await
            .map_err(|error| map_error(&error))
    }

    pub async fn terminate_other_sessions(&self, account: &str) -> Result<(), ApiError> {
        let client = self.sync_client(account).await?;
        client
            .terminate_all_other_sessions()
            .await
            .map_err(|error| map_error(&error))
    }

    pub async fn start_qr_login(
        self: &std::sync::Arc<Self>,
        app: &native_host::AppHandle,
    ) -> Result<QrLoginInfo, ApiError> {
        let signed_in = self.signed_in_accounts().await?;
        if signed_in.len() >= 10 {
            return Err(ApiError::new(
                "account_limit",
                "Plus Messenger supports up to 10 signed-in accounts. Log out of one before adding another.",
            ));
        }
        self.abort_qr_task().await;
        let previous = self.login.lock().await.take();
        if let Some(previous) = previous {
            let _ = previous.session.delete().await;
        }
        let flow = self.new_login_flow().await?;
        let flow_id = flow.session.account_key();
        let client = flow.client.clone();
        *self.login.lock().await = Some(flow);
        let (first_tx, first_rx) = tokio::sync::oneshot::channel();
        let task_state = self.clone();
        let task_app = app.clone();
        let task_flow = flow_id.clone();
        let task = tokio::spawn(async move {
            let mut first = Some(first_tx);
            let result = client
                .authorize_qr(|url| {
                    let svg = qr_svg(url).ok();
                    if let Some(first) = first.take() {
                        if let Some(svg) = svg.clone() {
                            let _ = first.send(QrLoginInfo {
                                flow_id: task_flow.clone(),
                                url: url.to_owned(),
                                svg,
                                expires: now_seconds() + 60,
                            });
                        }
                    }
                    emit_qr(
                        &task_app,
                        &task_flow,
                        QrLoginEvent {
                            flow_id: task_flow.clone(),
                            status: "url",
                            url: Some(url.to_owned()),
                            svg,
                            expires: None,
                            account_id: None,
                            message: None,
                        },
                    );
                })
                .await;
            match result {
                Ok(user) => match task_state
                    .complete_qr_login(&task_flow, &user, &task_app)
                    .await
                {
                    Ok(account_id) => emit_qr(
                        &task_app,
                        &task_flow,
                        QrLoginEvent {
                            flow_id: task_flow.clone(),
                            status: "authenticated",
                            url: None,
                            svg: None,
                            expires: None,
                            account_id: Some(account_id),
                            message: None,
                        },
                    ),
                    Err(error) => emit_qr(
                        &task_app,
                        &task_flow,
                        QrLoginEvent {
                            flow_id: task_flow.clone(),
                            status: "error",
                            url: None,
                            svg: None,
                            expires: None,
                            account_id: None,
                            message: Some(error.message.into()),
                        },
                    ),
                },
                Err(error) if error.is_session_password_needed() => {
                    if let Some(flow) = task_state.login.lock().await.as_mut() {
                        if flow.session.account_key() == task_flow {
                            flow.pending = PendingLogin::Password;
                        }
                    }
                    emit_qr(
                        &task_app,
                        &task_flow,
                        QrLoginEvent {
                            flow_id: task_flow.clone(),
                            status: "password",
                            url: None,
                            svg: None,
                            expires: None,
                            account_id: None,
                            message: None,
                        },
                    );
                }
                Err(error) => {
                    let mapped = map_error(&error);
                    let previous = {
                        let mut guard = task_state.login.lock().await;
                        if guard
                            .as_ref()
                            .is_some_and(|flow| flow.session.account_key() == task_flow)
                        {
                            guard.take()
                        } else {
                            None
                        }
                    };
                    if let Some(previous) = previous {
                        let _ = previous.session.delete().await;
                    }
                    emit_qr(
                        &task_app,
                        &task_flow,
                        QrLoginEvent {
                            flow_id: task_flow.clone(),
                            status: "error",
                            url: None,
                            svg: None,
                            expires: None,
                            account_id: None,
                            message: Some(mapped.message.into()),
                        },
                    );
                }
            }
            let mut slot = task_state.qr_task.lock().await;
            // This task cannot join itself; clearing the finished handle is enough.
            if slot.as_ref().is_some_and(|task| task.is_finished()) {
                *slot = None;
            }
        });
        *self.qr_task.lock().await = Some(task);
        match tokio::time::timeout(Duration::from_secs(20), first_rx).await {
            Ok(Ok(info)) => Ok(info),
            _ => {
                self.cancel_qr_login().await;
                Err(ApiError::new(
                    "qr_error",
                    "Telegram did not start the QR login in time. Check your connection and try again.",
                ))
            }
        }
    }

    async fn complete_qr_login(
        self: &std::sync::Arc<Self>,
        flow_id: &str,
        user: &User,
        app: &native_host::AppHandle,
    ) -> Result<String, ApiError> {
        let flow = {
            let mut guard = self.login.lock().await;
            if guard
                .as_ref()
                .is_some_and(|flow| flow.session.account_key() == flow_id)
            {
                guard.take()
            } else {
                None
            }
        };
        let Some(flow) = flow else {
            return Err(ApiError::new(
                "auth_step_required",
                "This QR login was canceled or replaced. Start a new QR login.",
            ));
        };
        let account = user.id.to_string();
        self.activate_login(flow, user, app).await?;
        Ok(account)
    }

    pub async fn cancel_qr_login(&self) {
        self.abort_qr_task().await;
        let previous = self.login.lock().await.take();
        if let Some(previous) = previous {
            let _ = previous.session.delete().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_svg_is_self_contained_and_escapes_nothing_from_the_url() {
        let svg = qr_svg("tg://login?token=abc-DEF_123").unwrap();
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains("<path"));
        assert!(!svg.contains("tg://login"));
        assert_ne!(svg, qr_svg("tg://login?token=other").unwrap());
    }

    #[test]
    fn two_factor_requests_accept_the_frontend_camel_case_fields() {
        let request: ChangeTwoFactorRequest = serde_json::from_value(serde_json::json!({
            "currentPassword": "old",
            "newPassword": "new",
            "hint": "hint"
        }))
        .unwrap();
        assert_eq!(request.current_password.0, "old");
        assert_eq!(request.new_password.0, "new");
        assert_eq!(request.hint.as_deref(), Some("hint"));
        let disabled: DisableTwoFactorRequest =
            serde_json::from_value(serde_json::json!({ "password": "secret" })).unwrap();
        assert_eq!(disabled.password.0, "secret");
    }
}
