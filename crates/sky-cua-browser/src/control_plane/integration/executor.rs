use super::super::DispatchOperation;
use super::*;

impl Executor for IntegrationExecutor {
    fn execute(
        &self,
        operation: DispatchOperation,
    ) -> Pin<Box<dyn Future<Output = ExecutorOutcome> + Send + 'static>> {
        let shared = Arc::clone(&self.shared);
        Box::pin(async move {
            let payload: IntegrationPayload = match serde_json::from_str(&operation.payload) {
                Ok(payload) => payload,
                Err(error) => {
                    return ExecutorOutcome::DefinitiveFailure(format!(
                        "invalid integration payload: {error}"
                    ));
                }
            };
            shared
                .browse
                .get()
                .expect("Browse configured before dispatch")
                .execute(&operation, payload)
                .await
        })
    }
}
