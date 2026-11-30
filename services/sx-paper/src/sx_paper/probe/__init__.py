"""Maker-vs-taker probe: is SX Bet flow better served by resting quotes or by taking?

history: coarse screen from the public SX tape and Polymarket 1-minute prices.
live:    records the SX tape and Polymarket top of book at sub-second resolution.
report:  scores the live recording with the maker quote rule and hedge latency.
"""
