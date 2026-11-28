#include "cmb/rel/l1_groups.hpp"

#include <algorithm>
#include <cctype>
#include <map>

namespace cmb::rel {

namespace {
std::string lower(std::string_view s) {
  std::string out(s);
  for (auto& ch : out) ch = static_cast<char>(std::tolower(static_cast<unsigned char>(ch)));
  return out;
}
bool has(const std::string& text, std::initializer_list<const char*> phrases) {
  return std::any_of(phrases.begin(), phrases.end(), [&](const char* p) { return text.find(p) != std::string::npos; });
}

// Wording that leaves room for every member to resolve NO.
constexpr std::initializer_list<const char*> kOpenEnded = {
    "none of the above", "no winner", "all markets will resolve no", "all markets resolve no",
    "every market will resolve no", "if no candidate", "if none of", "not listed", "unlisted",
};
// Wording that proves exactly one member resolves YES.
constexpr std::initializer_list<const char*> kExactlyOne = {
    "exactly one", "one and only one", "if no other listed", "will resolve to \"other\"", "resolve to other",
    "resolves to \"other\"", "the market for \"other\" will resolve yes",
};
}  // namespace

GroupVerdict classify_poly_group(const std::vector<const model::Contract*>& members,
                                 const std::set<std::string>& allow_list) {
  if (members.size() < 2) return {Exhaustive::no, "fewer than 2 members"};
  if (allow_list.count(members.front()->group_id)) return {Exhaustive::allow_list, "reviewed allow-list"};
  for (const auto* c : members)
    if (c->neg_risk_other) return {Exhaustive::no, "negRiskOther placeholder"};
  bool proof = false;
  for (const auto* c : members) {
    const std::string t = lower(c->rules);
    if (has(t, kOpenEnded)) return {Exhaustive::no, "open-ended wording in " + c->id.key};
    if (has(t, kExactlyOne)) proof = true;
  }
  // The proof must be backed by an actual fallback member when it names "Other".
  if (proof) {
    const bool other = std::any_of(members.begin(), members.end(), [](const auto* c) {
      const std::string g = lower(c->group_item);
      return g == "other" || g == "others" || g == "another";
    });
    bool names_other = false;
    for (const auto* c : members) names_other = names_other || lower(c->rules).find("other") != std::string::npos;
    bool exactly = false;
    for (const auto* c : members) exactly = exactly || has(lower(c->rules), {"exactly one", "one and only one"});
    if (exactly || (names_other && other)) return {Exhaustive::rules, "rule text proves one winner"};
    return {Exhaustive::no, "fallback named in rules but no Other member"};
  }
  return {Exhaustive::no, "no exactly-one proof"};
}

GroupVerdict classify_kalshi_event(const std::vector<const model::Contract*>& members) {
  if (members.size() < 2) return {Exhaustive::no, "fewer than 2 members"};
  struct Bucket {
    double lo, hi;
    bool open_lo, open_hi;
  };
  std::vector<Bucket> buckets;
  for (const auto* c : members) {
    if (c->strike_type == "less" && c->has_cap)
      buckets.push_back({0, c->cap_strike, true, false});
    else if (c->strike_type == "greater" && c->has_floor)
      buckets.push_back({c->floor_strike, 0, false, true});
    else if (c->strike_type == "between" && c->has_floor && c->has_cap)
      buckets.push_back({c->floor_strike, c->cap_strike, false, false});
    else
      return {Exhaustive::no, "not a strike ladder: " + c->id.key};
  }
  std::sort(buckets.begin(), buckets.end(), [](const Bucket& a, const Bucket& b) {
    if (a.open_lo != b.open_lo) return a.open_lo;
    if (a.open_hi != b.open_hi) return b.open_hi;
    return a.lo < b.lo;
  });
  if (!buckets.front().open_lo || !buckets.back().open_hi) return {Exhaustive::no, "an end bucket is missing"};
  for (std::size_t i = 1; i < buckets.size(); ++i) {
    if (buckets[i].open_lo || buckets[i - 1].open_hi) return {Exhaustive::no, "two open ends"};
    if (buckets[i].lo != buckets[i - 1].hi) return {Exhaustive::no, "gap or overlap in strikes"};
  }
  return {Exhaustive::strike_cover, "strikes cover the line"};
}

std::vector<Block> build_l1(const std::vector<model::Contract>& contracts, const std::set<std::string>& allow_list) {
  std::map<std::pair<model::Venue, std::string>, std::vector<const model::Contract*>> groups;
  for (const auto& c : contracts) {
    if (c.group_id.empty()) continue;
    if (c.id.venue == model::Venue::P && !c.neg_risk) continue;
    if (c.id.venue == model::Venue::K && !c.mutually_exclusive) continue;
    groups[{c.id.venue, c.group_id}].push_back(&c);
  }
  std::vector<Block> out;
  for (auto& [key, members] : groups) {
    if (members.size() < 2) continue;
    std::sort(members.begin(), members.end(), [](const auto* a, const auto* b) { return a->id < b->id; });
    const GroupVerdict v = key.first == model::Venue::P ? classify_poly_group(members, allow_list)
                                                          : classify_kalshi_event(members);
    Block b;
    b.layer = Layer::L1;
    b.basket = true;
    b.exhaustive = v.exhaustive != Exhaustive::no;
    b.notes.push_back(v.reason);
    Relation r;
    r.layer = Layer::L1;
    r.type = b.exhaustive ? RelType::partition : RelType::at_most_one;
    r.evidence = v.reason;
    for (const auto* c : members) {
      b.members.push_back(c->id);
      r.members.push_back(c->id);
      r.rules_hashes.push_back(c->rules_hash);
    }
    r.id = make_id(Layer::L1, r.type, r.members);
    b.id = "L1:" + std::string(1, model::venue_char(key.first)) + ":" + key.second;
    const int n = static_cast<int>(members.size());
    b.worlds = WorldSet(n);
    for (int i = 0; i < n; ++i) {
      std::vector<double> w(static_cast<std::size_t>(n), 0.0);
      w[static_cast<std::size_t>(i)] = 1.0;
      b.worlds.add(w);
    }
    if (!b.exhaustive) b.worlds.add(std::vector<double>(static_cast<std::size_t>(n), 0.0));
    std::vector<const std::string*> rules;
    for (const auto* c : members) rules.push_back(&c->rules);
    if (add_void_world(rules, b.worlds)) b.notes.push_back("void world");
    b.worlds.normalize();
    b.relations.push_back(std::move(r));
    out.push_back(std::move(b));
  }
  return out;
}

}  // namespace cmb::rel
