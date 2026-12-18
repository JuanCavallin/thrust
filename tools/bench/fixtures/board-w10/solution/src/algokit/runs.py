"""Longest strictly increasing contiguous run."""


def longest_run(nums: list[int]) -> tuple[int, int]:
    if not nums:
        return (0, 0)
    best_start, best_len = 0, 1
    start = 0
    for i in range(1, len(nums) + 1):
        if i == len(nums) or nums[i] <= nums[i - 1]:
            if i - start > best_len:
                best_start, best_len = start, i - start
            start = i
    return (best_start, best_len)
