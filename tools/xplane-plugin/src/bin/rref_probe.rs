// PROTOTYPE (diagnostic): RREF probe against a live X-Plane using the
// production codec. Run on ao-pc: rref_probe [host:port]
use autoortho_lib::xplane::udp::XPlaneUdpClient;
use std::net::SocketAddr;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arg = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:49000".into());
    let addr: SocketAddr = arg.parse()?;
    println!("probing X-Plane RREF at {addr}");
    let client = XPlaneUdpClient::connect(addr).await?;
    client
        .request_dataref(2, 0, "sim/flightmodel/position/latitude")
        .await?;
    println!("subscribe sent, waiting up to 10s for values...");
    match tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client.receive_response(),
    )
    .await
    {
        Ok(Ok(values)) => println!("REPLY: {values:?}"),
        Ok(Err(e)) => println!("NO REPLY: {e:?}"),
        Err(_) => println!("NO REPLY: 10s timeout"),
    }
    Ok(())
}
