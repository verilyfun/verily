// When the program closes an escrow of two payouts that its creator ended the
// moment it was funded, with the shortest refund delay: how many payouts were
// released, how many seconds after the end, and whether it closes. The Mollusk
// suite asks the built program, and `verily_rewards` its own copy of the rule.
[
	(0, 259_199, false),
	(1, 259_199, false),
	(0, 259_200, true),
	(2, 1, true),
]
