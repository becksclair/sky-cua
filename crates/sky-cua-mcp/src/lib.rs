//! Model Context Protocol server for the Computer Use client.
//!
//! [`mcp_server::serve`] speaks JSON-RPC on stdio and runs each tool call
//! against a [`DaemonClient`]. [`mcp_tools`] holds the tool definitions, their
//! argument parsing and the shape of every reply. The client binary supplies
//! the daemon connection, so nothing here launches or locates the service.

pub mod app_state;
mod browser_rank_models;
pub mod heuristics;
pub mod mcp_server;
pub mod mcp_tools;
pub mod output_shapes;

pub use mcp_tools::{DaemonClient, McpService};
