"""Normalize the pumpdata.fun archive to the Rust replayer's integer TSV."""
import argparse
import json
from pathlib import Path

import duckdb

SOL = "So11111111111111111111111111111111111111112"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path, help="Flat archive directory with trades, events, launches and graduations")
    parser.add_argument("output", type=Path, help="New normalized TSV")
    args = parser.parse_args()
    trades = sorted(args.archive.glob("*-of-*.parquet"))
    launches = sorted(args.archive.glob("*-launches.parquet"))
    graduations = sorted(args.archive.glob("*-graduations.parquet"))
    events = sorted(args.archive.glob("*-events.parquet"))
    mapping = args.output.with_suffix(".mints.tsv")
    if not (trades and launches and graduations and events):
        parser.error("trades, events, launches and graduations Parquet files are required")
    if args.output.exists() or mapping.exists() or args.output == mapping:
        parser.error("choose a new output path ending in .tsv")
    with duckdb.connect() as db:
        db.execute("SET threads = 4")
        db.execute("SET memory_limit = '3GB'")
        db.read_parquet([str(p) for p in trades]).create_view("archive")
        db.read_parquet([str(p) for p in launches]).create_view("launches")
        db.read_parquet([str(p) for p in graduations]).create_view("graduations")
        db.read_parquet([str(p) for p in events]).create_view("events")
        counts = db.execute("""
            SELECT count(*), count(*) FILTER (WHERE NOT failed),
                   min(slot), max(slot) FROM archive
        """).fetchone()
        receipt_path = args.archive / "receipt.json"
        if receipt_path.exists():
            receipt = json.loads(receipt_path.read_text())
            rows = receipt["rows"]
            expected = (rows["trades_landed"] + rows["trades_failed"],
                        rows["trades_landed"], receipt["first_slot"], receipt["last_slot"])
            if counts != expected:
                raise ValueError(f"archive counts/slot bounds {counts} do not match receipt {expected}")
        print("archive rows, landed, first and last slot:", counts, flush=True)
        db.execute("""
            CREATE TEMP TABLE cohort AS
            SELECT mint, creator, supply, slot, idx, ts AS launched,
                   row_number() OVER (ORDER BY mint)::UINTEGER AS mint_id
            FROM launches WHERE quote_mint = ? AND decimals = 6 AND supply > 0
        """, [SOL])
        db.execute("""
            CREATE TEMP TABLE tape AS
            WITH grad AS (
                SELECT a AS mint, b AS pool, min(ts) AS migrated
                FROM events WHERE kind = 'migrate' GROUP BY a, b
            )
            SELECT t.ts, t.slot, t.idx, t.seq, c.mint_id, t.wallet, c.creator,
                   CASE t.side WHEN 'buy' THEN 1 ELSE -1 END AS direction,
                   CASE WHEN g.mint IS NOT NULL AND t.sol_lamports >= g.quote_amount
                        THEN t.sol_lamports - g.quote_amount::BIGINT
                        ELSE t.sol_lamports END AS sol,
                   CASE WHEN t.venue = 'curve' THEN
                        greatest(t.token_amount::HUGEINT - coalesce(g.token_amount, 0)::HUGEINT, 0)
                        ELSE t.token_amount::HUGEINT END AS qty,
                   CASE WHEN t.venue = 'curve' THEN t.r1 ELSE t.r2 + coalesce(t.r3, 0) END::UBIGINT AS q,
                   CASE WHEN t.venue = 'curve' THEN t.r2 ELSE t.r1 END::UBIGINT AS b,
                   CASE WHEN t.venue = 'curve' THEN t.r3 ELSE t.r2 END::UBIGINT AS real_q,
                   CASE WHEN t.venue = 'curve' THEN greatest(t.r2 - 279900000000000, 0)
                        ELSE t.r1 END::UBIGINT AS real_b,
                   t.venue = 'pumpswap' AS pool, c.supply, c.launched,
                   CASE WHEN t.venue = 'pumpswap' THEN coalesce(d.migrated, 0) ELSE 0 END AS migrated
            FROM archive t JOIN cohort c USING (mint)
            LEFT JOIN grad d ON t.mint = d.mint AND t.pool = d.pool
            LEFT JOIN graduations g ON t.venue = 'curve' AND t.mint = g.mint
                  AND t.slot = g.slot AND t.idx = g.idx AND t.side = 'buy'
                  AND t.r2 <= 279900000000001
            WHERE NOT t.failed AND t.quote_mint = ? AND t.wallet IS NOT NULL
              AND t.sol_lamports >= 0 AND t.token_amount IS NOT NULL
              AND t.r1 > 0 AND t.r2 > 0 AND t.side IN ('buy','sell')
              AND (t.slot, t.idx) >= (c.slot, c.idx)
              AND ((t.venue = 'curve' AND t.r3 >= 0)
                   OR (t.venue = 'pumpswap' AND t.migration_pool AND t.pool_base_mint = t.mint
                       AND d.migrated IS NOT NULL AND t.ts BETWEEN d.migrated AND d.migrated + 900))
        """, [SOL])
        print("cohort size:", db.sql("SELECT count(*) FROM cohort").fetchone()[0])
        print("rows, mints, maximum real SOL by venue:", db.sql("""
            SELECT pool, count(*), count(DISTINCT mint_id), max(real_q) / 1e9
            FROM tape GROUP BY pool ORDER BY pool
        """).fetchall())
        print("final curve reserve for pool-observed mints (lamports):", db.sql("""
            WITH finals AS (
                SELECT mint_id, max(real_q) AS q FROM tape WHERE NOT pool
                AND mint_id IN (SELECT mint_id FROM tape WHERE pool) GROUP BY mint_id
            )
            SELECT min(q), median(q), max(q) FROM finals
        """).fetchone())
        db.execute("""
            CREATE TEMP TABLE wallets AS
            SELECT wallet, row_number() OVER (ORDER BY wallet)::UINTEGER AS id
            FROM (SELECT wallet FROM tape UNION SELECT creator AS wallet FROM cohort)
        """)
        db.execute("""
            COPY (SELECT ts, slot, idx, seq, mint_id, trader.id, coalesce(owner.id, 0), direction,
                         sol, qty, q, b, real_q, real_b, pool, supply, migrated, launched
                  FROM tape
                  JOIN wallets trader ON tape.wallet = trader.wallet
                  LEFT JOIN wallets owner ON tape.creator = owner.wallet
                  ORDER BY slot, idx, seq, mint_id)
            TO ? (DELIMITER '\t', HEADER false, NULL '')
        """, [str(args.output)])
        db.execute("""
            COPY (SELECT mint_id, mint FROM cohort ORDER BY mint_id)
            TO ? (DELIMITER '\t', HEADER true)
        """, [str(mapping)])


if __name__ == "__main__":
    main()
