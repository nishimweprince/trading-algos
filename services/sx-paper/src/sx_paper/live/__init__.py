"""sx-live: live (and shadow) trading of strategies B and C on SX Bet, hedged on Polymarket.

This is the only part of the sx_paper package that signs or sends orders. It runs as its own
unit (`sxp-live`) on a host where Polymarket orders are allowed (Dublin). Live P&L never
counts toward any pre-registered gate (PLAN.md §2.7).
"""
