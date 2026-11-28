#include <cstdlib>
#include <cstring>
#include <thread>

#include "check.hpp"
#include "net_util.hpp"
#include "cmb/common/crypto.hpp"
#include "cmb/common/http.hpp"
#include "cmb/common/net.hpp"
#include "cmb/common/ws.hpp"

using namespace cmb;
using cmb::test::require;
using cmb::test::require_eq;


CMB_TEST(url_parsing) {
  net::Url u;
  require(net::parse_url("wss://ws-subscriptions-clob.polymarket.com/ws/market", u), "wss");
  require(u.tls && u.port == 443 && u.host == "ws-subscriptions-clob.polymarket.com" && u.path == "/ws/market", "wss parts");
  require(net::parse_url("http://127.0.0.1:8080", u) && !u.tls && u.port == 8080 && u.path == "/", "http with port");
  require(!net::parse_url("ftp://x", u), "unknown scheme");
}

CMB_TEST(response_parser_pieces) {
  http::ResponseParser p;
  const std::string text = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-A: b\r\n\r\nhello";
  for (std::size_t i = 0; i + 1 < text.size(); ++i) require(!p.feed(&text[i], 1), "incomplete");
  require(p.feed(&text.back(), 1) && p.body() == "hello" && p.header("x-a") == "b", "byte by byte");
  p.reset();
  require(p.feed("HTTP/1.1 200 OK\r\n\r\npartial", 26) == false, "read to close");
  require(p.finish_on_close() && p.body() == "partial" && !p.keep_alive(), "completes on close");
  p.reset();
  const std::string two = "HTTP/1.1 204 No Content\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nx";
  require(p.feed(two.data(), two.size()) && p.status() == 204, "first pipelined");
  p.reset();
  require(p.feed("", 0) && p.body() == "x", "second from the leftover");
}

CMB_TEST(http_client_plain_and_tls) {
  run_http(false);
  run_http(true);
}

CMB_TEST(http_channel_one_in_flight) {
  Server server(test_tls_server());
  server.run([](Peer& peer) {
    for (int i = 0; i < 2; ++i) {
      peer.read_until("\r\n\r\n");
      peer.write("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    }
  });
  net::Url url;
  net::parse_url("https://localhost:" + std::to_string(server.port()), url);
  http::Channel channel(url);
  std::string error;
  require(channel.connect(error), error);
  for (int i = 0; i < 2; ++i) {
    std::string request;
    http::write_request(request, "GET", url.host, "/time", "", "");
    require(channel.send(request) && channel.busy(), "sent");
    require(!channel.send(request), "a second request waits");
    int r = 0;
    for (int spin = 0; spin < 2'000'000 && r == 0; ++spin) r = channel.poll();
    require(r == 1 && channel.response().body() == "ok", "response");
    channel.release();
    require(!channel.busy(), "released");
  }
  server.join();
}

CMB_TEST(websocket_frames) {
  Server server(test_tls_server());
  std::string got_text;
  int got_pong = 0;
  server.run([&](Peer& peer) {
    const auto head = peer.read_until("\r\n\r\n");
    const auto k = head.find("Sec-WebSocket-Key: ") + 19;
    const auto key = head.substr(k, head.find("\r\n", k) - k);
    require(head.find("X-Auth: yes\r\n") != std::string::npos, "extra handshake header");
    peer.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " +
               ws_accept(key) + "\r\n\r\n" + server_frame(0x81, "hello"));
    peer.write(server_frame(0x01, "frag") + server_frame(0x89, "p") + server_frame(0x80, "mented"));
    peer.write(server_frame(0x81, std::string(300, 'x')));
    for (int i = 0; i < 2; ++i) {
      auto [op, payload] = client_frame(peer);
      if (op == 0xA) ++got_pong;
      if (op == 0x1) got_text = payload;
    }
    peer.write(server_frame(0x88, "\x03\xe8"));
  });
  ws::Client client;
  net::Url url;
  net::parse_url("wss://localhost:" + std::to_string(server.port()) + "/ws", url);
  std::string error;
  require(client.connect(url, "X-Auth: yes\r\n", error), error);
  std::vector<std::string> messages;
  for (int spin = 0; spin < 5'000'000 && messages.size() < 3; ++spin)
    client.poll([&](std::string_view m) { messages.emplace_back(m); });
  require(messages.size() == 3, "three messages");
  require_eq(messages[0], std::string("hello"), "first message (sent with the handshake reply)");
  require_eq(messages[1], std::string("fragmented"), "fragments joined around a ping");
  require(messages[2] == std::string(300, 'x'), "16-bit length");
  require(client.send_text(R"({"type":"market"})"), "send text");
  bool alive = true;
  for (int spin = 0; spin < 5'000'000 && alive; ++spin) alive = client.poll([](std::string_view) {});
  require(!alive && client.close_code() == 1000, "closed by the server with 1000");
  server.join();
  require(got_pong == 1, "ping answered with a pong");
  require_eq(got_text, std::string(R"({"type":"market"})"), "client frame masked correctly");
}

CMB_TEST(no_proxy_matching) {
  const std::string np = "localhost,127.0.0.0/8,.svc.cluster.local,*.example.org,pypi.org,10.0.0.0/8";
  require(net::proxy_bypassed("localhost", np), "exact");
  require(net::proxy_bypassed("127.0.0.1", np), "CIDR");
  require(net::proxy_bypassed("10.66.0.2", np), "WireGuard range stays direct");
  require(net::proxy_bypassed("a.b.svc.cluster.local", np), ".suffix");
  require(net::proxy_bypassed("api.example.org", np), "*.suffix");
  require(!net::proxy_bypassed("example.org.evil.com", np), "suffix must match the end");
  require(!net::proxy_bypassed("gamma-api.polymarket.com", np), "venue goes via proxy");
  require(!net::proxy_bypassed("notpypi.org", np), "no partial label match");
  require(net::proxy_bypassed("anything", "*"), "star");
}

// HTTPS_PROXY: the client tunnels with CONNECT, then speaks HTTP to the target
// through the proxy socket. The target name never resolves: only the proxy does.
CMB_TEST(http_via_connect_proxy) {
  Server proxy;
  proxy.run([](Peer& p) {
    const std::string connect = p.read_until("\r\n\r\n");
    require(connect.rfind("CONNECT venue.invalid:80 HTTP/1.1\r\n", 0) == 0, "CONNECT line: " + connect);
    p.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    const std::string req = p.read_until("\r\n\r\n");
    require(req.rfind("GET /time HTTP/1.1", 0) == 0, "request through the tunnel");
    p.write("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
  });
  const char* old_proxy = std::getenv("HTTPS_PROXY");
  const char* old_no = std::getenv("NO_PROXY");
  const std::string saved_proxy = old_proxy ? old_proxy : "", saved_no = old_no ? old_no : "";
  ::setenv("HTTPS_PROXY", ("http://127.0.0.1:" + std::to_string(proxy.port())).c_str(), 1);
  ::setenv("NO_PROXY", "localhost", 1);
  http::Client client("http://venue.invalid", "cmb-test/0.1", 3000);
  const auto r = client.get("/time", "");
  if (old_proxy) ::setenv("HTTPS_PROXY", saved_proxy.c_str(), 1); else ::unsetenv("HTTPS_PROXY");
  if (old_no) ::setenv("NO_PROXY", saved_no.c_str(), 1); else ::unsetenv("NO_PROXY");
  proxy.join();
  require(r.status == 200 && r.body == "ok", "response via proxy: " + r.error);
}
